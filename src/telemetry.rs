//! Automatic word-timing telemetry sent asynchronously to Axiom (Personal Free tier).
//!
//! Design goals:
//! - Always on seamlessly with zero impact on user-facing timing latency or errors.
//! - Strict flat schema (~60 fixed top-level fields) so Axiom's 256-field dataset cap is never hit.
//! - Large/nested payloads (raw ElevenLabs Scribe & Forced Alignment JSON, quality diagnostics, timings) are stored as
//!   serialized JSON strings — and transparently gzip+base64 encoded if any single field exceeds `MAX_PLAIN_FIELD_BYTES`
//!   so Axiom's 1 MB field limit is never exceeded.
//! - Durable local spool (`<home>/telemetry/pending/*.json.gz`) retries offline events with backoff on the next upload
//!   or next app launch.
//! - No audio bytes, local file paths, OS usernames, or API keys are ever sent.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use chrono::SecondsFormat;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde_json::{json, Map, Value};
use tokio::sync::Notify;

use crate::{config, log};

const SCHEMA_VERSION: u32 = 1;
const DEFAULT_AXIOM_URL: &str = "https://eu-central-1.aws.edge.axiom.co";
const DEFAULT_DATASET: &str = "singalong-timing";
/// Above this byte length, a serialized JSON field is stored gzipped+base64 in its `*_gz_b64` sibling column
/// so we stay comfortably under Axiom's 1 MB per-field limit.
const MAX_PLAIN_FIELD_BYTES: usize = 900_000;
/// Cap the offline spool directory so permanently offline installs never grow unbounded.
const MAX_SPOOL_BYTES: u64 = 25 * 1024 * 1024;
const MAX_SPOOL_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
/// Cap raw error bodies logged from upstream APIs.
const MAX_ERROR_BODY_CHARS: usize = 4_000;

static RUN_MODE: OnceLock<&'static str> = OnceLock::new();
static INSTALL_ID: OnceLock<String> = OnceLock::new();
static SEQUENCE: AtomicU64 = AtomicU64::new(0);
static NOTIFY: OnceLock<Arc<Notify>> = OnceLock::new();
static WORKER_STARTED: AtomicBool = AtomicBool::new(false);
static MISSING_CONFIG_LOGGED: AtomicBool = AtomicBool::new(false);

/// Allowed frontend feedback event kinds for `POST /api/telemetry/event`.
pub const ALLOWED_FEEDBACK_KINDS: &[&str] = &[
    "source_switched",
    "fa_review_override",
    "lyrics_audit_decision",
    "transcript_review_applied",
    "suggested_repeats_applied",
    "manual_timing_edit",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointConfig {
    pub base_url: String,
    pub dataset: String,
    pub token: String,
}

impl EndpointConfig {
    /// Resolve the Axiom ingest URL:
    /// - If `base_url` already carries an explicit path (e.g. `https://eu-central-1.aws.edge.axiom.co/v1/ingest/singalong-timing`), use it as-is.
    /// - If `base_url` is the legacy `api.axiom.co` host, use `/v1/datasets/{dataset}/ingest`.
    /// - Otherwise (Axiom regional edge hosts like `eu-central-1.aws.edge.axiom.co` and local mock servers), use `/v1/ingest/{dataset}`.
    pub fn ingest_url(&self) -> String {
        let trimmed = self.base_url.trim_end_matches('/');
        let after_scheme = trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("http://"))
            .unwrap_or(trimmed);
        if after_scheme.contains('/') {
            return trimmed.to_string();
        }
        if after_scheme.eq_ignore_ascii_case("api.axiom.co") {
            format!("{}/v1/datasets/{}/ingest", trimmed, self.dataset)
        } else {
            format!("{}/v1/ingest/{}", trimmed, self.dataset)
        }
    }
}

/// Record whether this process is running as the Windows desktop window or `--server`.
pub fn set_run_mode(mode: &'static str) {
    let _ = RUN_MODE.set(mode);
}

pub fn run_mode() -> &'static str {
    RUN_MODE.get().copied().unwrap_or("server")
}

pub fn git_sha() -> &'static str {
    option_env!("SINGALONG_GIT_SHA").unwrap_or("unknown")
}

fn env_non_empty(names: &[&str]) -> Option<String> {
    for name in names {
        if let Ok(v) = std::env::var(name) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Resolve the Axiom endpoint and ingest token from runtime `.env`/environment or compile-time release secrets.
/// Returns `None` under `#[cfg(test)]` unless explicitly tested via `send_batch_to` / `flush_spool_to`, so unit tests
/// never leak events to a real Axiom dataset.
pub fn resolve_config() -> Option<EndpointConfig> {
    if cfg!(test) {
        return None;
    }
    resolve_config_inner()
}

fn resolve_config_inner() -> Option<EndpointConfig> {
    let token = env_non_empty(&["SINGALONG_AXIOM_TOKEN", "AXIOM_INGEST_TOKEN"]).or_else(|| {
        option_env!("SINGALONG_AXIOM_TOKEN")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    })?;
    let dataset = env_non_empty(&["SINGALONG_AXIOM_DATASET", "AXIOM_DATASET"])
        .or_else(|| {
            option_env!("SINGALONG_AXIOM_DATASET")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        })
        .unwrap_or_else(|| DEFAULT_DATASET.to_string());
    let base_url = env_non_empty(&[
        "SINGALONG_TELEMETRY_URL",
        "SINGALONG_AXIOM_URL",
        "AXIOM_EDGE_URL",
    ])
    .or_else(|| {
        option_env!("SINGALONG_AXIOM_URL")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    })
    .unwrap_or_else(|| DEFAULT_AXIOM_URL.to_string());
    Some(EndpointConfig {
        base_url,
        dataset,
        token,
    })
}

/// Generate a fresh RFC-4122-shaped UUID v4 without external crate dependencies.
pub fn new_uuid() -> String {
    let mut bytes = [0u8; 16];
    let now_nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();

    let mut h1 = RandomState::new().build_hasher();
    h1.write_u128(now_nanos);
    h1.write_u64(seq);
    h1.write_u32(pid);
    let hi = h1.finish();

    let mut h2 = RandomState::new().build_hasher();
    h2.write_u64(hi.rotate_left(17));
    h2.write_u128(now_nanos.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    h2.write_u64(seq.wrapping_add(1));
    let lo = h2.finish();

    bytes[..8].copy_from_slice(&hi.to_be_bytes());
    bytes[8..].copy_from_slice(&lo.to_be_bytes());
    // Version 4 & RFC 4122 variant
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

pub fn new_attempt_id() -> String {
    new_uuid()
}

fn telemetry_dir() -> Option<PathBuf> {
    config::try_paths().map(|p| p.home.join("telemetry"))
}

fn pending_dir() -> Option<PathBuf> {
    telemetry_dir().map(|d| d.join("pending"))
}

/// Persistent anonymous per-installation UUID stored in `<home>/telemetry/install_id`.
pub fn install_id() -> String {
    INSTALL_ID
        .get_or_init(|| {
            if let Some(dir) = telemetry_dir() {
                let path = dir.join("install_id");
                if let Ok(existing) = std::fs::read_to_string(&path) {
                    let trimmed = existing.trim();
                    if !trimmed.is_empty() && trimmed.len() <= 64 {
                        return trimmed.to_string();
                    }
                }
                let id = new_uuid();
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::write(&path, &id);
                id
            } else {
                new_uuid()
            }
        })
        .clone()
}

/// Remove known API keys/tokens from error messages before shipping telemetry.
pub fn scrub_secrets(text: &str) -> String {
    let mut out = text.to_string();
    for var in [
        "ELEVENLABS_API_KEY",
        "XI_API_KEY",
        "GOOGLE_AI_API_KEY",
        "GEMINI_API_KEY",
        "YOUTUBE_API_KEY",
        "SINGALONG_AXIOM_TOKEN",
        "AXIOM_INGEST_TOKEN",
    ] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if trimmed.len() >= 6 {
                out = out.replace(trimmed, "***");
            }
        }
    }
    if let Some(compiled) = option_env!("SINGALONG_AXIOM_TOKEN") {
        let trimmed = compiled.trim();
        if trimmed.len() >= 6 {
            out = out.replace(trimmed, "***");
        }
    }
    out
}

/// Truncate a raw upstream error body to a safe UTF-8 character budget and scrub secrets.
pub fn sanitize_error_body(body: &str) -> String {
    let scrubbed = scrub_secrets(body);
    let truncated: String = scrubbed.chars().take(MAX_ERROR_BODY_CHARS).collect();
    truncated
}

/// Normalize a YouTube (or HTTP) URL for telemetry, stripping share-tracking params (`si`, `pp`, `utm_*`, etc.).
pub fn sanitize_url(raw: Option<&str>) -> Option<String> {
    let url = raw?.trim();
    if url.is_empty() {
        return None;
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return None;
    }
    let Some((base, query)) = url.split_once('?') else {
        return Some(url.to_string());
    };
    let lower = base.to_ascii_lowercase();
    let is_youtube = lower.contains("youtube.com/") || lower.contains("youtu.be/");
    if !is_youtube {
        return Some(url.to_string());
    }
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            let key = pair.split('=').next().unwrap_or("").to_ascii_lowercase();
            matches!(key.as_str(), "v" | "t" | "list" | "index" | "start")
        })
        .collect();
    if kept.is_empty() {
        Some(base.to_string())
    } else {
        Some(format!("{}?{}", base, kept.join("&")))
    }
}

/// Insert a JSON value as a compact string under `plain_key` (or gzipped+base64 under `gz_key` if larger than
/// `MAX_PLAIN_FIELD_BYTES`) so nested payloads never inflate Axiom's column count or exceed its 1 MB field limit.
pub fn insert_payload_field(
    obj: &mut Map<String, Value>,
    plain_key: &str,
    gz_key: &str,
    value: &Value,
) {
    let Ok(serialized) = serde_json::to_string(value) else {
        return;
    };
    insert_string_or_gz(obj, plain_key, gz_key, &serialized);
}

fn insert_string_or_gz(obj: &mut Map<String, Value>, plain_key: &str, gz_key: &str, text: &str) {
    if text.len() <= MAX_PLAIN_FIELD_BYTES {
        obj.insert(plain_key.into(), Value::String(text.to_string()));
        return;
    }
    if let Ok(compressed) = gzip_bytes(text.as_bytes()) {
        let encoded = base64::engine::general_purpose::STANDARD.encode(compressed);
        obj.insert(gz_key.into(), Value::String(encoded));
    } else {
        // Fallback: keep a safe prefix if compression somehow fails
        let prefix: String = text.chars().take(MAX_PLAIN_FIELD_BYTES / 2).collect();
        obj.insert(plain_key.into(), Value::String(prefix));
    }
}

/// Decode a string field stored via `insert_string_or_gz` (plain UTF-8 or gzipped+base64).
pub fn decode_string_field(event: &Value, plain_key: &str, gz_key: &str) -> Option<String> {
    if let Some(s) = event.get(plain_key).and_then(Value::as_str) {
        return Some(s.to_string());
    }
    let b64 = event.get(gz_key).and_then(Value::as_str)?;
    let compressed = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let mut decoder = GzDecoder::new(compressed.as_slice());
    let mut out = String::new();
    decoder.read_to_string(&mut out).ok()?;
    Some(out)
}

/// Decode a JSON payload field stored via `insert_payload_field` (used by tests and `examples/replay_timing.rs`).
pub fn decode_payload_field(event: &Value, plain_key: &str, gz_key: &str) -> Option<Value> {
    let text = decode_string_field(event, plain_key, gz_key)?;
    serde_json::from_str(&text).ok()
}

fn gzip_bytes(input: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(input)?;
    encoder.finish()
}

fn base_event(event_type: &str, attempt_id: &str) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(
        "_time".into(),
        json!(chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)),
    );
    map.insert("schema_version".into(), json!(SCHEMA_VERSION));
    map.insert("event_type".into(), json!(event_type));
    map.insert("attempt_id".into(), json!(attempt_id));
    map.insert("install_id".into(), json!(install_id()));
    map.insert("app_version".into(), json!(env!("CARGO_PKG_VERSION")));
    map.insert("git_sha".into(), json!(git_sha()));
    map.insert("os".into(), json!(std::env::consts::OS));
    map.insert("run_mode".into(), json!(run_mode()));
    map
}

/// Input context gathered by the HTTP handler for a `/api/ai/time-words` attempt.
#[derive(Debug, Default, Clone)]
pub struct TimingRequestContext {
    pub attempt_id: String,
    pub parent_attempt_id: Option<String>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub verses: Vec<String>,
    pub audio_mode: Option<String>,
    pub same_timeline: bool,
    pub karaoke_from_singer: bool,
    pub singer_recorded: bool,
    pub window: Option<(f64, f64)>,
    pub karaoke_youtube_url: Option<String>,
    pub singer_youtube_url: Option<String>,
    pub singer_ext: Option<String>,
    pub singer_bytes: Option<u64>,
    pub singer_duration_sec: Option<f64>,
    pub karaoke_ext: Option<String>,
    pub karaoke_bytes: Option<u64>,
    pub karaoke_duration_sec: Option<f64>,
    pub audio_trim_start: Option<f64>,
}

/// Detailed pipeline telemetry captured inside `auto_timing::time_song_at` (on both success and failure).
#[derive(Debug, Default, Clone)]
pub struct TimingPipelineReport {
    pub language: Option<String>,
    pub keyterms_count: usize,
    pub singer_sha256: Option<String>,
    pub karaoke_sha256: Option<String>,
    pub lyrics_sha256: Option<String>,
    pub reused_scribe: bool,
    pub reused_forced: bool,
    pub reused_sync: bool,
    pub latency_ms_total: u64,
    pub latency_ms_sync: Option<u64>,
    pub latency_ms_scribe: Option<u64>,
    pub latency_ms_fa: Option<u64>,
    pub offset_seconds: Option<f64>,
    pub sync_agreement: Option<f64>,
    pub scribe_http_status: Option<u16>,
    pub scribe_raw: Option<Value>,
    pub scribe_error: Option<String>,
    pub scribe_error_body: Option<String>,
    pub fa_http_status: Option<u16>,
    pub fa_raw: Option<Value>,
    pub fa_error: Option<String>,
    pub fa_error_body: Option<String>,
    pub timing_source: Option<String>,
    pub omitted_repeats: Option<bool>,
    pub fa_accepted: Option<bool>,
    pub fa_level: Option<String>,
    pub fa_reason: Option<String>,
    pub fa_properly_timed: Option<usize>,
    pub fa_total_words: Option<usize>,
    pub fa_shared_anchors: Option<usize>,
    pub fa_agreeing_anchors: Option<usize>,
    pub fa_loss: Option<f64>,
    pub fa_median_loss: Option<f64>,
    pub unfitted_verse_count: Option<usize>,
    pub unfitted_line_count: Option<usize>,
    pub untimed_verse_count: Option<usize>,
    pub fa_health_mismatch: Option<bool>,
    pub fa_health_flagged_count: Option<usize>,
    pub fa_health_overall_loss: Option<f64>,
    pub suggested_repeat_count: Option<usize>,
    pub warning_count: Option<usize>,
    pub warnings: Vec<String>,
    pub fa_quality: Option<Value>,
    pub fa_health: Option<Value>,
    pub result_snapshot: Option<Value>,
    pub billed_audio_seconds: Option<f64>,
    pub scribe_cost_usd: Option<f64>,
    pub fa_cost_usd: Option<f64>,
    pub cost_usd: Option<f64>,
    pub error_stage: Option<String>,
    pub error_message: Option<String>,
}

/// Build the flat Axiom event for a `/api/ai/time-words` attempt (success or failure).
pub fn build_timing_attempt_event(
    ctx: &TimingRequestContext,
    report: &TimingPipelineReport,
) -> Map<String, Value> {
    let mut ev = base_event("timing_attempt", &ctx.attempt_id);
    ev.insert("provider".into(), json!("elevenlabs"));
    if let Some(parent) = ctx.parent_attempt_id.as_deref().filter(|s| !s.is_empty()) {
        ev.insert("parent_attempt_id".into(), json!(parent));
    }
    if let Some(t) = ctx.title.as_deref().filter(|s| !s.is_empty()) {
        ev.insert("title".into(), json!(t));
    }
    if let Some(a) = ctx.artist.as_deref().filter(|s| !s.is_empty()) {
        ev.insert("artist".into(), json!(a));
    }
    if let Some(lang) = report.language.as_deref().filter(|s| !s.is_empty()) {
        ev.insert("language".into(), json!(lang));
    }

    let lyrics_text = ctx.verses.join("\n\n");
    let word_count: usize = ctx
        .verses
        .iter()
        .map(|v| v.split_whitespace().count())
        .sum();
    ev.insert("verse_count".into(), json!(ctx.verses.len()));
    ev.insert("word_count".into(), json!(word_count));
    ev.insert("keyterms_count".into(), json!(report.keyterms_count));
    insert_string_or_gz(&mut ev, "lyrics_text", "lyrics_text_gz_b64", &lyrics_text);

    match ctx.window {
        Some((start, end)) => {
            ev.insert("mode".into(), json!("window"));
            ev.insert("window_start".into(), json!(start));
            ev.insert("window_end".into(), json!(end));
        }
        None => {
            ev.insert("mode".into(), json!("full"));
        }
    }
    if let Some(am) = ctx.audio_mode.as_deref().filter(|s| !s.is_empty()) {
        ev.insert("audio_mode".into(), json!(am));
    }
    ev.insert("same_timeline".into(), json!(ctx.same_timeline));
    ev.insert("karaoke_from_singer".into(), json!(ctx.karaoke_from_singer));
    ev.insert("singer_recorded".into(), json!(ctx.singer_recorded));

    if let Some(url) = sanitize_url(ctx.karaoke_youtube_url.as_deref()) {
        ev.insert("karaoke_youtube_url".into(), json!(url));
    }
    if let Some(url) = sanitize_url(ctx.singer_youtube_url.as_deref()) {
        ev.insert("singer_youtube_url".into(), json!(url));
    }
    if let Some(ext) = ctx.singer_ext.as_deref() {
        ev.insert("singer_ext".into(), json!(ext));
    }
    if let Some(b) = ctx.singer_bytes {
        ev.insert("singer_bytes".into(), json!(b));
    }
    if let Some(d) = ctx.singer_duration_sec.filter(|d| d.is_finite()) {
        ev.insert("singer_duration_sec".into(), json!(d));
    }
    if let Some(ext) = ctx.karaoke_ext.as_deref() {
        ev.insert("karaoke_ext".into(), json!(ext));
    }
    if let Some(b) = ctx.karaoke_bytes {
        ev.insert("karaoke_bytes".into(), json!(b));
    }
    if let Some(d) = ctx.karaoke_duration_sec.filter(|d| d.is_finite()) {
        ev.insert("karaoke_duration_sec".into(), json!(d));
    }
    if let Some(t) = ctx.audio_trim_start.filter(|t| t.is_finite()) {
        ev.insert("audio_trim_start".into(), json!(t));
    }

    if let Some(h) = report.singer_sha256.as_deref() {
        ev.insert("singer_sha256".into(), json!(h));
    }
    if let Some(h) = report.karaoke_sha256.as_deref() {
        ev.insert("karaoke_sha256".into(), json!(h));
    }
    if let Some(h) = report.lyrics_sha256.as_deref() {
        ev.insert("lyrics_sha256".into(), json!(h));
    }

    ev.insert("reused_scribe".into(), json!(report.reused_scribe));
    ev.insert("reused_forced".into(), json!(report.reused_forced));
    ev.insert("reused_sync".into(), json!(report.reused_sync));

    let status = if report.error_message.is_some() {
        "error"
    } else {
        "ok"
    };
    ev.insert("status".into(), json!(status));
    if let Some(stage) = report.error_stage.as_deref() {
        ev.insert("error_stage".into(), json!(stage));
    }
    if let Some(err) = report.error_message.as_deref() {
        ev.insert("error_message".into(), json!(scrub_secrets(err)));
    }

    ev.insert("latency_ms_total".into(), json!(report.latency_ms_total));
    if let Some(ms) = report.latency_ms_sync {
        ev.insert("latency_ms_sync".into(), json!(ms));
    }
    if let Some(ms) = report.latency_ms_scribe {
        ev.insert("latency_ms_scribe".into(), json!(ms));
    }
    if let Some(ms) = report.latency_ms_fa {
        ev.insert("latency_ms_fa".into(), json!(ms));
    }

    if let Some(v) = report.offset_seconds.filter(|v| v.is_finite()) {
        ev.insert("offset_seconds".into(), json!(v));
    }
    if let Some(v) = report.sync_agreement.filter(|v| v.is_finite()) {
        ev.insert("sync_agreement".into(), json!(v));
    }
    if let Some(s) = report.scribe_http_status {
        ev.insert("scribe_http_status".into(), json!(s));
    }
    if let Some(e) = report.scribe_error.as_deref() {
        ev.insert("scribe_error".into(), json!(scrub_secrets(e)));
    }
    if let Some(s) = report.fa_http_status {
        ev.insert("fa_http_status".into(), json!(s));
    }
    if let Some(e) = report.fa_error.as_deref() {
        ev.insert("fa_error".into(), json!(scrub_secrets(e)));
    }

    if let Some(src) = report.timing_source.as_deref() {
        ev.insert("timing_source".into(), json!(src));
    }
    if let Some(b) = report.omitted_repeats {
        ev.insert("omitted_repeats".into(), json!(b));
    }
    if let Some(b) = report.fa_accepted {
        ev.insert("fa_accepted".into(), json!(b));
    }
    if let Some(l) = report.fa_level.as_deref() {
        ev.insert("fa_level".into(), json!(l));
    }
    if let Some(r) = report.fa_reason.as_deref() {
        ev.insert("fa_reason".into(), json!(r));
    }
    if let Some(n) = report.fa_properly_timed {
        ev.insert("fa_properly_timed".into(), json!(n));
    }
    if let Some(n) = report.fa_total_words {
        ev.insert("fa_total_words".into(), json!(n));
    }
    if let Some(n) = report.fa_shared_anchors {
        ev.insert("fa_shared_anchors".into(), json!(n));
    }
    if let Some(n) = report.fa_agreeing_anchors {
        ev.insert("fa_agreeing_anchors".into(), json!(n));
    }
    if let Some(v) = report.fa_loss.filter(|v| v.is_finite()) {
        ev.insert("fa_loss".into(), json!(v));
    }
    if let Some(v) = report.fa_median_loss.filter(|v| v.is_finite()) {
        ev.insert("fa_median_loss".into(), json!(v));
    }
    if let Some(n) = report.unfitted_verse_count {
        ev.insert("unfitted_verse_count".into(), json!(n));
    }
    if let Some(n) = report.unfitted_line_count {
        ev.insert("unfitted_line_count".into(), json!(n));
    }
    if let Some(n) = report.untimed_verse_count {
        ev.insert("untimed_verse_count".into(), json!(n));
    }
    if let Some(b) = report.fa_health_mismatch {
        ev.insert("fa_health_mismatch".into(), json!(b));
    }
    if let Some(n) = report.fa_health_flagged_count {
        ev.insert("fa_health_flagged_count".into(), json!(n));
    }
    if let Some(v) = report.fa_health_overall_loss.filter(|v| v.is_finite()) {
        ev.insert("fa_health_overall_loss".into(), json!(v));
    }
    if let Some(n) = report.suggested_repeat_count {
        ev.insert("suggested_repeat_count".into(), json!(n));
    }
    if let Some(n) = report.warning_count {
        ev.insert("warning_count".into(), json!(n));
    }

    if !report.warnings.is_empty() {
        insert_payload_field(
            &mut ev,
            "warnings_json",
            "warnings_gz_b64",
            &json!(report.warnings),
        );
    }
    if let Some(q) = report.fa_quality.as_ref() {
        insert_payload_field(&mut ev, "fa_quality_json", "fa_quality_gz_b64", q);
    }
    if let Some(h) = report.fa_health.as_ref() {
        insert_payload_field(&mut ev, "fa_health_json", "fa_health_gz_b64", h);
    }
    if let Some(res) = report.result_snapshot.as_ref() {
        insert_payload_field(&mut ev, "result_json", "result_gz_b64", res);
    }
    if let Some(raw) = report.scribe_raw.as_ref() {
        insert_payload_field(&mut ev, "scribe_raw_json", "scribe_raw_gz_b64", raw);
    } else if let Some(body) = report.scribe_error_body.as_deref() {
        ev.insert(
            "scribe_raw_json".into(),
            Value::String(sanitize_error_body(body)),
        );
    }
    if let Some(raw) = report.fa_raw.as_ref() {
        insert_payload_field(&mut ev, "fa_raw_json", "fa_raw_gz_b64", raw);
    } else if let Some(body) = report.fa_error_body.as_deref() {
        ev.insert(
            "fa_raw_json".into(),
            Value::String(sanitize_error_body(body)),
        );
    }

    let billed_scribe = report.scribe_cost_usd.is_some_and(|c| c > 0.0);
    let billed_fa = report.fa_cost_usd.is_some_and(|c| c > 0.0);
    let model = match (billed_scribe, billed_fa) {
        (true, true) => Some("scribe_v2+forced_alignment"),
        (true, false) => Some("scribe_v2"),
        (false, true) => Some("forced_alignment"),
        (false, false) if report.reused_scribe => Some("cached"),
        (false, false) => None,
    };
    if let Some(m) = model {
        ev.insert("model".into(), json!(m));
    }
    if let Some(s) = report.billed_audio_seconds.filter(|v| v.is_finite()) {
        ev.insert("billed_audio_seconds".into(), json!(s));
    }
    if let Some(c) = report.scribe_cost_usd.filter(|v| v.is_finite()) {
        ev.insert("scribe_cost_usd".into(), json!(c));
    }
    if let Some(c) = report.fa_cost_usd.filter(|v| v.is_finite()) {
        ev.insert("fa_cost_usd".into(), json!(c));
    }
    if let Some(c) = report.cost_usd.filter(|v| v.is_finite()) {
        ev.insert("cost_usd".into(), json!(c));
    }

    ev
}

/// Extract standardized flat cost/token columns from a Gemini `cost` / `audit_cost` map.
fn insert_gemini_cost_map(ev: &mut Map<String, Value>, c: &Map<String, Value>) {
    if let Some(m) = c.get("model").and_then(Value::as_str) {
        ev.insert("model".into(), json!(m));
    }
    for key in [
        "input_tokens",
        "output_tokens",
        "thinking_tokens",
        "search_query_count",
    ] {
        if let Some(n) = c.get(key).and_then(Value::as_i64) {
            ev.insert(key.into(), json!(n));
        }
    }
    for key in ["input_cost_usd", "output_cost_usd", "search_cost_usd"] {
        if let Some(v) = c.get(key).and_then(Value::as_f64).filter(|v| v.is_finite()) {
            ev.insert(key.into(), json!(v));
        }
    }
    if let Some(total) = c
        .get("total_cost_usd")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
    {
        ev.insert("cost_usd".into(), json!(total));
    }
}

fn insert_gemini_cost(ev: &mut Map<String, Value>, cost: Option<&Value>) {
    if let Some(c) = cost.and_then(Value::as_object) {
        insert_gemini_cost_map(ev, c);
    }
}

/// Record a `/api/ai/time-words` attempt (success or failure) asynchronously.
pub fn record_timing_attempt(ctx: &TimingRequestContext, report: &TimingPipelineReport) {
    let ev = build_timing_attempt_event(ctx, report);
    emit(ev);
}

/// Build the flat Axiom event for a Layer 2 `/api/ai/audit-lyrics` run linked to `attempt_id`.
#[allow(clippy::too_many_arguments)]
pub fn build_lyrics_audit_event(
    attempt_id: &str,
    title: Option<&str>,
    artist: Option<&str>,
    karaoke_youtube_url: Option<&str>,
    singer_youtube_url: Option<&str>,
    flagged_verses: &[usize],
    latency_ms: u64,
    result: Result<&Map<String, Value>, &str>,
) -> Map<String, Value> {
    let mut ev = base_event("lyrics_audit", attempt_id);
    ev.insert("provider".into(), json!("gemini"));
    if let Some(t) = title.filter(|s| !s.is_empty()) {
        ev.insert("title".into(), json!(t));
    }
    if let Some(a) = artist.filter(|s| !s.is_empty()) {
        ev.insert("artist".into(), json!(a));
    }
    if let Some(url) = sanitize_url(karaoke_youtube_url) {
        ev.insert("karaoke_youtube_url".into(), json!(url));
    }
    if let Some(url) = sanitize_url(singer_youtube_url) {
        ev.insert("singer_youtube_url".into(), json!(url));
    }
    ev.insert("latency_ms_total".into(), json!(latency_ms));
    insert_payload_field(
        &mut ev,
        "flagged_verses_json",
        "flagged_verses_gz_b64",
        &json!(flagged_verses),
    );
    match result {
        Ok(out) => {
            ev.insert("status".into(), json!("ok"));
            let reused = out
                .get("reused_audit")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            ev.insert("reused_audit".into(), json!(reused));
            if let Some(cost) = out.get("audit_cost") {
                insert_gemini_cost(&mut ev, Some(cost));
            } else {
                ev.insert("cost_usd".into(), json!(0.0));
            }
            if let Some(audit) = out.get("lyrics_audit") {
                if let Some(m) = audit.get("overall_match").and_then(Value::as_str) {
                    ev.insert("audit_overall_match".into(), json!(m));
                }
                if let Some(s) = audit.get("summary_he").and_then(Value::as_str) {
                    ev.insert("audit_summary_he".into(), json!(s));
                }
                if let Some(c) = audit.get("changes").and_then(Value::as_array) {
                    ev.insert("audit_changes_count".into(), json!(c.len()));
                }
                insert_payload_field(&mut ev, "lyrics_audit_json", "lyrics_audit_gz_b64", audit);
            }
        }
        Err(err) => {
            ev.insert("status".into(), json!("error"));
            ev.insert("error_stage".into(), json!("lyrics_audit"));
            ev.insert("error_message".into(), json!(scrub_secrets(err)));
        }
    }
    ev
}

/// Record a Layer 2 `/api/ai/audit-lyrics` run linked to `attempt_id`.
#[allow(clippy::too_many_arguments)]
pub fn record_lyrics_audit(
    attempt_id: &str,
    title: Option<&str>,
    artist: Option<&str>,
    karaoke_youtube_url: Option<&str>,
    singer_youtube_url: Option<&str>,
    flagged_verses: &[usize],
    latency_ms: u64,
    result: Result<&Map<String, Value>, &str>,
) {
    emit(build_lyrics_audit_event(
        attempt_id,
        title,
        artist,
        karaoke_youtube_url,
        singer_youtube_url,
        flagged_verses,
        latency_ms,
        result,
    ));
}

/// Build the flat Axiom event for `/api/ai/find-lyrics` (Gemini + Google Search grounding).
pub fn build_lyrics_search_event(
    attempt_id: &str,
    title: &str,
    artist: &str,
    latency_ms: u64,
    incurred_cost: Option<&Map<String, Value>>,
    result: Result<&Map<String, Value>, &str>,
) -> Map<String, Value> {
    let mut ev = base_event("lyrics_search", attempt_id);
    ev.insert("provider".into(), json!("gemini"));
    if !title.trim().is_empty() {
        ev.insert("title".into(), json!(title.trim()));
    }
    if !artist.trim().is_empty() {
        ev.insert("artist".into(), json!(artist.trim()));
    }
    ev.insert("latency_ms_total".into(), json!(latency_ms));
    match result {
        Ok(out) => {
            ev.insert("status".into(), json!("ok"));
            if let Some(cost) = out.get("cost") {
                insert_gemini_cost(&mut ev, Some(cost));
            } else if let Some(c) = incurred_cost {
                insert_gemini_cost_map(&mut ev, c);
            }
            if let Some(url) = sanitize_url(out.get("source_url").and_then(Value::as_str)) {
                ev.insert("source_url".into(), json!(url));
            }
            if let Some(lyrics) = out.get("lyrics").and_then(Value::as_str) {
                let verses: Vec<&str> = lyrics
                    .split("\n\n")
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .collect();
                let words: usize = verses.iter().map(|v| v.split_whitespace().count()).sum();
                ev.insert("verse_count".into(), json!(verses.len()));
                ev.insert("word_count".into(), json!(words));
                insert_string_or_gz(&mut ev, "lyrics_text", "lyrics_text_gz_b64", lyrics);
            }
        }
        Err(err) => {
            ev.insert("status".into(), json!("error"));
            ev.insert("error_stage".into(), json!("lyrics_search"));
            ev.insert("error_message".into(), json!(scrub_secrets(err)));
            if let Some(c) = incurred_cost {
                insert_gemini_cost_map(&mut ev, c);
            }
        }
    }
    ev
}

/// Record a `/api/ai/find-lyrics` call (success or failure) with token usage and USD cost.
pub fn record_lyrics_search(
    title: &str,
    artist: &str,
    latency_ms: u64,
    incurred_cost: Option<&Map<String, Value>>,
    result: Result<&Map<String, Value>, &str>,
) {
    let attempt_id = new_attempt_id();
    emit(build_lyrics_search_event(
        &attempt_id,
        title,
        artist,
        latency_ms,
        incurred_cost,
        result,
    ));
}

/// Build the flat Axiom event for `/api/ai/generate-background` (Gemini image generation).
#[allow(clippy::too_many_arguments)]
pub fn build_background_generation_event(
    attempt_id: &str,
    title: &str,
    artist: &str,
    has_custom_prompt: bool,
    text_color: &str,
    latency_ms: u64,
    incurred_cost: Option<&Map<String, Value>>,
    result: Result<&Map<String, Value>, &str>,
) -> Map<String, Value> {
    let mut ev = base_event("background_generation", attempt_id);
    ev.insert("provider".into(), json!("gemini"));
    if !title.trim().is_empty() {
        ev.insert("title".into(), json!(title.trim()));
    }
    if !artist.trim().is_empty() {
        ev.insert("artist".into(), json!(artist.trim()));
    }
    ev.insert("has_custom_prompt".into(), json!(has_custom_prompt));
    if !text_color.trim().is_empty() {
        ev.insert("text_color".into(), json!(text_color.trim()));
    }
    ev.insert("latency_ms_total".into(), json!(latency_ms));
    match result {
        Ok(out) => {
            ev.insert("status".into(), json!("ok"));
            if let Some(cost) = out.get("cost") {
                insert_gemini_cost(&mut ev, Some(cost));
            } else if let Some(c) = incurred_cost {
                insert_gemini_cost_map(&mut ev, c);
            }
        }
        Err(err) => {
            ev.insert("status".into(), json!("error"));
            ev.insert("error_stage".into(), json!("background_generation"));
            ev.insert("error_message".into(), json!(scrub_secrets(err)));
            if let Some(c) = incurred_cost {
                insert_gemini_cost_map(&mut ev, c);
            }
        }
    }
    ev
}

/// Record a `/api/ai/generate-background` call (success or failure) with token usage and USD cost.
pub fn record_background_generation(
    title: &str,
    artist: &str,
    has_custom_prompt: bool,
    text_color: &str,
    latency_ms: u64,
    incurred_cost: Option<&Map<String, Value>>,
    result: Result<&Map<String, Value>, &str>,
) {
    let attempt_id = new_attempt_id();
    emit(build_background_generation_event(
        &attempt_id,
        title,
        artist,
        has_custom_prompt,
        text_color,
        latency_ms,
        incurred_cost,
        result,
    ));
}

/// Record a seamless post-timing UI signal (FA↔Scribe switch, review swap, audit approval/dismissal, etc.).
#[allow(clippy::too_many_arguments)]
pub fn record_timing_feedback(
    attempt_id: &str,
    feedback_kind: &str,
    title: Option<&str>,
    artist: Option<&str>,
    karaoke_youtube_url: Option<&str>,
    singer_youtube_url: Option<&str>,
    detail: Option<&Value>,
) {
    let mut ev = base_event("timing_feedback", attempt_id);
    ev.insert("feedback_kind".into(), json!(feedback_kind));
    if let Some(t) = title.filter(|s| !s.is_empty()) {
        ev.insert("title".into(), json!(t));
    }
    if let Some(a) = artist.filter(|s| !s.is_empty()) {
        ev.insert("artist".into(), json!(a));
    }
    if let Some(url) = sanitize_url(karaoke_youtube_url) {
        ev.insert("karaoke_youtube_url".into(), json!(url));
    }
    if let Some(url) = sanitize_url(singer_youtube_url) {
        ev.insert("singer_youtube_url".into(), json!(url));
    }
    if let Some(d) = detail {
        insert_payload_field(&mut ev, "feedback_detail_json", "feedback_detail_gz_b64", d);
    }
    emit(ev);
}

fn notifier() -> Arc<Notify> {
    NOTIFY.get_or_init(|| Arc::new(Notify::new())).clone()
}

/// Start the background telemetry uploader if configured; also drains any spooled events left from offline sessions.
pub fn start_background_uploader() {
    let Some(cfg) = resolve_config() else {
        if !cfg!(test) && !MISSING_CONFIG_LOGGED.swap(true, Ordering::Relaxed) {
            log::info(
                "Telemetry inactive: no SINGALONG_AXIOM_TOKEN compiled in or set in environment",
            );
        }
        return;
    };
    let Some(dir) = pending_dir() else {
        return;
    };
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    if WORKER_STARTED.swap(true, Ordering::SeqCst) {
        notifier().notify_one();
        return;
    }
    let notify = notifier();
    handle.spawn(async move {
        uploader_loop(dir, cfg, notify).await;
    });
}

/// Serialize, gzip, spool to `<home>/telemetry/pending/`, and wake the background uploader. Never blocks on network.
pub fn emit(event: Map<String, Value>) {
    if resolve_config().is_none() {
        return;
    }
    let Some(dir) = pending_dir() else {
        return;
    };
    let payload = Value::Array(vec![Value::Object(event)]);
    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return;
    };
    let Ok(gz) = gzip_bytes(&bytes) else {
        return;
    };
    if let Err(e) = write_spool_file(&dir, &gz) {
        log::warn(&format!("Telemetry spool write failed: {}", e));
        return;
    }
    prune_spool(&dir, MAX_SPOOL_BYTES, MAX_SPOOL_AGE);
    start_background_uploader();
    notifier().notify_one();
}

fn write_spool_file(dir: &Path, gz: &[u8]) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let stem = format!("{:016}_{:06}_{}", ms, seq, &new_uuid()[..8]);
    let tmp = dir.join(format!("{}.tmp", stem));
    let final_path = dir.join(format!("{}.json.gz", stem));
    std::fs::write(&tmp, gz)?;
    std::fs::rename(&tmp, &final_path)?;
    Ok(final_path)
}

fn list_spool_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".json.gz"))
        })
        .collect();
    files.sort();
    files
}

fn prune_spool(dir: &Path, max_bytes: u64, max_age: Duration) {
    let now = SystemTime::now();
    let mut kept: Vec<(PathBuf, u64)> = Vec::new();
    let mut total: u64 = 0;

    for path in list_spool_files(dir) {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let expired = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age > max_age);
        if expired {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        let len = meta.len();
        total = total.saturating_add(len);
        kept.push((path, len));
    }

    // Evict oldest files first (list_spool_files is sorted oldest -> newest by timestamp prefix)
    for (path, len) in kept {
        if total <= max_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum UploadOutcome {
    Delivered,
    DropPermanent,
    RetryLater,
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(format!(
            "sing-along-studio/{} ({})",
            env!("CARGO_PKG_VERSION"),
            git_sha()
        ))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .build()
        .expect("HTTP client")
}

async fn upload_gzip_batch(
    http: &reqwest::Client,
    cfg: &EndpointConfig,
    gz_body: Vec<u8>,
) -> UploadOutcome {
    let resp = match http
        .post(cfg.ingest_url())
        .header("Authorization", format!("Bearer {}", cfg.token))
        .header("Content-Type", "application/json")
        .header("Content-Encoding", "gzip")
        .body(gz_body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            log::warn(&format!(
                "Telemetry upload failed (will retry): {}",
                scrub_secrets(&e.to_string())
            ));
            return UploadOutcome::RetryLater;
        }
    };
    let status = resp.status().as_u16();
    if (200..300).contains(&status) {
        return UploadOutcome::Delivered;
    }
    let body = resp.text().await.unwrap_or_default();
    let snippet: String = scrub_secrets(&body).chars().take(200).collect();
    if matches!(status, 400 | 413 | 422) {
        log::warn(&format!(
            "Telemetry batch rejected permanently (HTTP {}): {}",
            status, snippet
        ));
        UploadOutcome::DropPermanent
    } else {
        log::warn(&format!(
            "Telemetry upload HTTP {} (will retry): {}",
            status, snippet
        ));
        UploadOutcome::RetryLater
    }
}

async fn flush_spool_once(http: &reqwest::Client, dir: &Path, cfg: &EndpointConfig) -> bool {
    prune_spool(dir, MAX_SPOOL_BYTES, MAX_SPOOL_AGE);
    for path in list_spool_files(dir) {
        let Ok(gz) = tokio::fs::read(&path).await else {
            let _ = tokio::fs::remove_file(&path).await;
            continue;
        };
        match upload_gzip_batch(http, cfg, gz).await {
            UploadOutcome::Delivered | UploadOutcome::DropPermanent => {
                let _ = tokio::fs::remove_file(&path).await;
            }
            UploadOutcome::RetryLater => {
                return false;
            }
        }
    }
    true
}

async fn uploader_loop(dir: PathBuf, cfg: EndpointConfig, notify: Arc<Notify>) {
    let http = http_client();
    let mut backoff_secs = 5u64;
    loop {
        if flush_spool_once(&http, &dir, &cfg).await {
            backoff_secs = 5;
            notify.notified().await;
        } else {
            let wait = Duration::from_secs(backoff_secs);
            backoff_secs = (backoff_secs * 3).min(300);
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = notify.notified() => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use axum::http::HeaderMap;
    use axum::routing::post;
    use axum::Router;
    use std::sync::Mutex;

    #[test]
    fn sanitize_url_strips_youtube_tracking_params_only() {
        assert_eq!(
            sanitize_url(Some(
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ&si=abc123&t=42&pp=xyz"
            )),
            Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42".into())
        );
        assert_eq!(
            sanitize_url(Some("https://youtu.be/dQw4w9WgXcQ?si=secret&t=10")),
            Some("https://youtu.be/dQw4w9WgXcQ?t=10".into())
        );
        assert_eq!(
            sanitize_url(Some("https://youtu.be/dQw4w9WgXcQ?si=onlytracking")),
            Some("https://youtu.be/dQw4w9WgXcQ".into())
        );
        assert_eq!(sanitize_url(Some("   ")), None);
        assert_eq!(sanitize_url(Some("file:///C:/secret.mp3")), None);
    }

    #[test]
    fn payload_field_stays_plain_when_small_and_gzips_when_oversized() {
        let mut small = Map::new();
        let v = json!({"words": [{"text": "שלום", "start": 1.0, "end": 1.5}]});
        insert_payload_field(&mut small, "scribe_raw_json", "scribe_raw_gz_b64", &v);
        assert!(small.contains_key("scribe_raw_json"));
        assert!(!small.contains_key("scribe_raw_gz_b64"));
        assert_eq!(
            decode_payload_field(
                &Value::Object(small),
                "scribe_raw_json",
                "scribe_raw_gz_b64"
            ),
            Some(v)
        );

        let mut big = Map::new();
        let huge_val = json!({
            "characters": (0..25_000).map(|i| json!({"text": "א", "start": i as f64 * 0.01, "end": i as f64 * 0.01 + 0.01})).collect::<Vec<_>>()
        });
        insert_payload_field(&mut big, "fa_raw_json", "fa_raw_gz_b64", &huge_val);
        assert!(!big.contains_key("fa_raw_json"));
        let gz_str = big.get("fa_raw_gz_b64").and_then(Value::as_str).unwrap();
        assert!(gz_str.len() < MAX_PLAIN_FIELD_BYTES);
        assert_eq!(
            decode_payload_field(&Value::Object(big), "fa_raw_json", "fa_raw_gz_b64"),
            Some(huge_val)
        );
    }

    #[test]
    fn timing_attempt_event_is_flat_and_captures_lyrics_urls_and_raw_responses() {
        let ctx = TimingRequestContext {
            attempt_id: new_attempt_id(),
            title: Some("הבה נרימה".into()),
            artist: Some("עממי".into()),
            verses: vec!["הבה נרימה\nנס ואבוקה".into(), "יחד פה כולנו".into()],
            audio_mode: Some("two_versions".into()),
            karaoke_youtube_url: Some("https://www.youtube.com/watch?v=kkk111&si=track".into()),
            singer_youtube_url: Some("https://youtu.be/sss222?si=track".into()),
            singer_duration_sec: Some(150.5),
            ..Default::default()
        };
        let report = TimingPipelineReport {
            language: Some("heb".into()),
            keyterms_count: 6,
            offset_seconds: Some(-0.45),
            sync_agreement: Some(0.92),
            timing_source: Some("forced_alignment".into()),
            fa_accepted: Some(true),
            fa_level: Some("good".into()),
            fa_reason: Some("ok".into()),
            scribe_raw: Some(json!({"words": [{"text": "הבה", "start": 1.0, "end": 1.4}]})),
            fa_raw: Some(
                json!({"loss": 0.42, "words": [{"text": "הבה", "start": 1.0, "end": 1.4, "loss": 0.42}]}),
            ),
            ..Default::default()
        };

        let ev = build_timing_attempt_event(&ctx, &report);
        // Every value must be a scalar (never a nested object/array) so Axiom's 256-field limit cannot be blown
        for (k, v) in &ev {
            assert!(
                !v.is_object() && !v.is_array(),
                "field {} must stay flat for Axiom, got {:?}",
                k,
                v
            );
        }
        assert_eq!(ev["status"], json!("ok"));
        assert_eq!(
            ev["lyrics_text"],
            json!("הבה נרימה\nנס ואבוקה\n\nיחד פה כולנו")
        );
        assert_eq!(
            ev["karaoke_youtube_url"],
            json!("https://www.youtube.com/watch?v=kkk111")
        );
        assert_eq!(ev["singer_youtube_url"], json!("https://youtu.be/sss222"));
        assert!(ev.contains_key("scribe_raw_json"));
        assert!(ev.contains_key("fa_raw_json"));
    }

    #[tokio::test]
    async fn spool_uploads_gzipped_batches_to_axiom_ingest_and_deletes_on_success() {
        let received: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = received.clone();
        let app = Router::new().route(
            "/v1/ingest/{dataset}",
            post(move |headers: HeaderMap, body: Bytes| {
                let captured = captured.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    assert_eq!(
                        headers
                            .get("content-encoding")
                            .and_then(|v| v.to_str().ok()),
                        Some("gzip")
                    );
                    let mut dec = GzDecoder::new(body.as_ref());
                    let mut json_str = String::new();
                    dec.read_to_string(&mut json_str).unwrap();
                    let val: Value = serde_json::from_str(&json_str).unwrap();
                    captured.lock().unwrap().push((auth, val));
                    axum::http::StatusCode::OK
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let ev = base_event("timing_attempt", "attempt-123");
        let gz = gzip_bytes(&serde_json::to_vec(&json!([ev])).unwrap()).unwrap();
        write_spool_file(dir.path(), &gz).unwrap();
        assert_eq!(list_spool_files(dir.path()).len(), 1);

        let cfg = EndpointConfig {
            base_url: format!("http://{}", addr),
            dataset: "singalong-timing".into(),
            token: "xaat-test-token".into(),
        };
        assert!(flush_spool_once(&http_client(), dir.path(), &cfg).await);
        assert!(list_spool_files(dir.path()).is_empty());

        let got = received.lock().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "Bearer xaat-test-token");
        assert_eq!(got[0].1[0]["attempt_id"], json!("attempt-123"));
    }

    #[test]
    fn prune_spool_enforces_size_limit_evicting_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        let p1 = dir.path().join("0000000000000001_000000_aaaaaaaa.json.gz");
        let p2 = dir.path().join("0000000000000002_000000_bbbbbbbb.json.gz");
        let p3 = dir.path().join("0000000000000003_000000_cccccccc.json.gz");
        std::fs::write(&p1, vec![0u8; 100]).unwrap();
        std::fs::write(&p2, vec![0u8; 100]).unwrap();
        std::fs::write(&p3, vec![0u8; 100]).unwrap();

        prune_spool(dir.path(), 200, Duration::from_secs(3600));
        assert!(!p1.exists());
        assert!(p2.exists());
        assert!(p3.exists());
    }

    #[test]
    fn ingest_url_matches_eu_edge_full_url_and_legacy_host() {
        let eu = EndpointConfig {
            base_url: DEFAULT_AXIOM_URL.into(),
            dataset: DEFAULT_DATASET.into(),
            token: "xaat-x".into(),
        };
        assert_eq!(
            eu.ingest_url(),
            "https://eu-central-1.aws.edge.axiom.co/v1/ingest/singalong-timing"
        );

        let explicit = EndpointConfig {
            base_url: "https://eu-central-1.aws.edge.axiom.co/v1/ingest/custom-ds/".into(),
            dataset: "ignored".into(),
            token: "xaat-x".into(),
        };
        assert_eq!(
            explicit.ingest_url(),
            "https://eu-central-1.aws.edge.axiom.co/v1/ingest/custom-ds"
        );

        let legacy = EndpointConfig {
            base_url: "https://api.axiom.co".into(),
            dataset: "singalong-timing".into(),
            token: "xaat-x".into(),
        };
        assert_eq!(
            legacy.ingest_url(),
            "https://api.axiom.co/v1/datasets/singalong-timing/ingest"
        );
    }

    fn assert_flat(ev: &Map<String, Value>) {
        for (k, v) in ev {
            assert!(
                !v.is_object() && !v.is_array(),
                "field {} must stay flat for Axiom, got {:?}",
                k,
                v
            );
        }
    }

    #[test]
    fn timing_attempt_emits_provider_model_and_cost_fields() {
        let ctx = TimingRequestContext {
            attempt_id: "att-cost".into(),
            verses: vec!["one two".into()],
            ..Default::default()
        };
        let paid = TimingPipelineReport {
            billed_audio_seconds: Some(180.0),
            scribe_cost_usd: Some(0.024),
            fa_cost_usd: Some(0.01),
            cost_usd: Some(0.034),
            ..Default::default()
        };
        let ev = build_timing_attempt_event(&ctx, &paid);
        assert_flat(&ev);
        assert_eq!(ev["provider"], json!("elevenlabs"));
        assert_eq!(ev["model"], json!("scribe_v2+forced_alignment"));
        assert_eq!(ev["billed_audio_seconds"], json!(180.0));
        assert_eq!(ev["scribe_cost_usd"], json!(0.024));
        assert_eq!(ev["fa_cost_usd"], json!(0.01));
        assert_eq!(ev["cost_usd"], json!(0.034));

        let cached = TimingPipelineReport {
            reused_scribe: true,
            reused_forced: true,
            billed_audio_seconds: Some(0.0),
            scribe_cost_usd: Some(0.0),
            fa_cost_usd: Some(0.0),
            cost_usd: Some(0.0),
            ..Default::default()
        };
        let ev_cached = build_timing_attempt_event(&ctx, &cached);
        assert_eq!(ev_cached["model"], json!("cached"));
        assert_eq!(ev_cached["cost_usd"], json!(0.0));

        let failed_before_api = TimingPipelineReport {
            error_stage: Some("sync".into()),
            error_message: Some("too short".into()),
            ..Default::default()
        };
        let ev_err = build_timing_attempt_event(&ctx, &failed_before_api);
        assert_eq!(ev_err["status"], json!("error"));
        assert!(!ev_err.contains_key("model"));
        assert!(!ev_err.contains_key("cost_usd"));
    }

    #[test]
    fn gemini_paid_operation_events_emit_flat_cost_and_handle_errors_and_cache() {
        // 1. lyrics_audit (fresh + cached)
        let mut audit_out = Map::new();
        audit_out.insert("reused_audit".into(), json!(false));
        audit_out.insert(
            "audit_cost".into(),
            json!({
                "model": "gemini-3-flash-preview",
                "input_tokens": 4000,
                "output_tokens": 300,
                "thinking_tokens": 200,
                "input_cost_usd": 0.002,
                "output_cost_usd": 0.0015,
                "total_cost_usd": 0.0035,
            }),
        );
        audit_out.insert(
            "lyrics_audit".into(),
            json!({"overall_match": "major_mismatch", "summary_he": "ok", "changes": []}),
        );
        let ev_audit = build_lyrics_audit_event(
            "att-1",
            Some("Song"),
            Some("Artist"),
            None,
            None,
            &[1],
            1200,
            Ok(&audit_out),
        );
        assert_flat(&ev_audit);
        assert_eq!(ev_audit["event_type"], json!("lyrics_audit"));
        assert_eq!(ev_audit["provider"], json!("gemini"));
        assert_eq!(ev_audit["model"], json!("gemini-3-flash-preview"));
        assert_eq!(ev_audit["input_tokens"], json!(4000));
        assert_eq!(ev_audit["output_tokens"], json!(300));
        assert_eq!(ev_audit["thinking_tokens"], json!(200));
        assert_eq!(ev_audit["cost_usd"], json!(0.0035));

        let mut cached_audit = Map::new();
        cached_audit.insert("reused_audit".into(), json!(true));
        let ev_audit_cached =
            build_lyrics_audit_event("att-1", None, None, None, None, &[1], 5, Ok(&cached_audit));
        assert_eq!(ev_audit_cached["reused_audit"], json!(true));
        assert_eq!(ev_audit_cached["cost_usd"], json!(0.0));

        // 2. lyrics_search (success + error with partial incurred cost)
        let mut search_cost = Map::new();
        search_cost.insert("model".into(), json!("gemini-3-flash-preview"));
        search_cost.insert("input_tokens".into(), json!(1500));
        search_cost.insert("output_tokens".into(), json!(250));
        search_cost.insert("search_query_count".into(), json!(2));
        search_cost.insert("input_cost_usd".into(), json!(0.00075));
        search_cost.insert("output_cost_usd".into(), json!(0.00075));
        search_cost.insert("search_cost_usd".into(), json!(0.07));
        search_cost.insert("total_cost_usd".into(), json!(0.0015));

        let mut search_out = Map::new();
        search_out.insert("lyrics".into(), json!("line one\n\nline two"));
        search_out.insert(
            "source_url".into(),
            json!("https://shironet.mako.co.il/song?si=drop"),
        );
        search_out.insert("cost".into(), Value::Object(search_cost.clone()));
        let ev_search = build_lyrics_search_event(
            "att-2",
            "הללויה",
            "גלי עטרי",
            2400,
            Some(&search_cost),
            Ok(&search_out),
        );
        assert_flat(&ev_search);
        assert_eq!(ev_search["event_type"], json!("lyrics_search"));
        assert_eq!(ev_search["provider"], json!("gemini"));
        assert_eq!(ev_search["cost_usd"], json!(0.0015));
        assert_eq!(ev_search["search_query_count"], json!(2));
        assert_eq!(ev_search["search_cost_usd"], json!(0.07));
        assert_eq!(ev_search["verse_count"], json!(2));
        assert_eq!(ev_search["word_count"], json!(4));

        let ev_search_err = build_lyrics_search_event(
            "att-3",
            "Unknown",
            "Artist",
            900,
            Some(&search_cost),
            Err("no pages found"),
        );
        assert_flat(&ev_search_err);
        assert_eq!(ev_search_err["status"], json!("error"));
        assert_eq!(ev_search_err["cost_usd"], json!(0.0015));

        // 3. background_generation (success without PNG bytes + error with refusal cost)
        let mut bg_cost = Map::new();
        bg_cost.insert("model".into(), json!("gemini-3.1-flash-image"));
        bg_cost.insert("input_tokens".into(), json!(300));
        bg_cost.insert("output_tokens".into(), json!(1500));
        bg_cost.insert("input_cost_usd".into(), json!(0.00015));
        bg_cost.insert("output_cost_usd".into(), json!(0.09));
        bg_cost.insert("total_cost_usd".into(), json!(0.09015));

        let mut bg_out = Map::new();
        bg_out.insert("png_base64".into(), json!("iVBORw0KGgoAAAANSUhEUg=="));
        bg_out.insert("cost".into(), Value::Object(bg_cost.clone()));
        let ev_bg = build_background_generation_event(
            "att-4",
            "Song",
            "Artist",
            true,
            "#ffffff",
            4100,
            Some(&bg_cost),
            Ok(&bg_out),
        );
        assert_flat(&ev_bg);
        assert_eq!(ev_bg["event_type"], json!("background_generation"));
        assert_eq!(ev_bg["provider"], json!("gemini"));
        assert_eq!(ev_bg["model"], json!("gemini-3.1-flash-image"));
        assert_eq!(ev_bg["cost_usd"], json!(0.09015));
        assert_eq!(ev_bg["has_custom_prompt"], json!(true));
        assert!(!ev_bg.contains_key("png_base64"));

        let ev_bg_err = build_background_generation_event(
            "att-5",
            "Song",
            "Artist",
            false,
            "#ffffff",
            1800,
            Some(&bg_cost),
            Err("blocked by safety"),
        );
        assert_flat(&ev_bg_err);
        assert_eq!(ev_bg_err["status"], json!("error"));
        assert_eq!(ev_bg_err["cost_usd"], json!(0.09015));
    }
}
