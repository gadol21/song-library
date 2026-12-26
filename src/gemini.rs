//! Gemini API over REST, sending exactly what the Python app's google-genai SDK sent: the same JSON bodies
//! (serialized like Python's json.dumps), the same resumable upload protocol and mime types.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::py;
use crate::py_tables::{MIME_ENCODINGS_MAP, MIME_SUFFIX_MAP, MIME_TYPES};

pub const GEMINI_MODEL: &str = "gemini-helium";

/// Reasoning effort: "minimal", "low", "medium", "high" or "xhigh" (override with GEMINI_THINKING_LEVEL in .env).
/// Default is "high" (matching Gemini Helium's recommended default) for careful extraction/verification; set
/// GEMINI_THINKING_LEVEL=minimal, low or medium for faster/cheaper runs, or xhigh if needed.
const THINKING_LEVEL_DEFAULT: &str = "high";
const THINKING_LEVELS: [&str; 5] = ["minimal", "low", "medium", "high", "xhigh"];

pub fn thinking_level() -> String {
    thinking_level_with_default(THINKING_LEVEL_DEFAULT)
}

pub fn thinking_level_with_default(default: &str) -> String {
    let level = std::env::var("GEMINI_THINKING_LEVEL")
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if THINKING_LEVELS.contains(&level.as_str()) {
        level
    } else if THINKING_LEVELS.contains(&default) {
        default.into()
    } else {
        THINKING_LEVEL_DEFAULT.into()
    }
}

/// The SDK sent the level as its enum value
pub fn thinking_config() -> Value {
    thinking_config_with_default(THINKING_LEVEL_DEFAULT)
}

pub fn thinking_config_with_default(default: &str) -> Value {
    json!({"thinking_level": thinking_level_with_default(default).to_uppercase()})
}

/// Paid-tier prices of `gemini-helium` in USD per 1M tokens. Output includes thinking tokens;
/// implicit context caching applies automatically to repeated prompt prefixes (>= 4,096 tokens).
/// Source: https://ai.google.dev/gemini-api/docs/pricing
const INPUT_PRICE_PER_MILLION: f64 = 1.50;
const CACHED_INPUT_PRICE_PER_MILLION: f64 = 0.075;
const OUTPUT_PRICE_PER_MILLION: f64 = 7.50;

/// Env var holding the key (first one set wins)
pub const API_KEY_VARS: [&str; 3] = ["GOOGLE_AI_API_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY"];

/// Google sometimes answers "high demand" (503); retry a few times before giving up
const BUSY_RETRIES: u32 = 3;
const BUSY_RETRY_DELAY_SECONDS: u64 = 8;

/// Transient rate limits (HTTP 429 RPM/TPM/IPM/spend bursts) are retried with exponential backoff + jitter
/// so high-concurrency batches can run at full speed and recover cleanly from bursts.
const RATE_LIMIT_RETRIES: u32 = 5;
const RATE_LIMIT_BASE_DELAY_MS: u64 = 4_000;
const RATE_LIMIT_MAX_DELAY_MS: u64 = 65_000;
/// If Google asks us to wait longer than this (e.g. a daily quota reset), fail fast instead of stalling.
const RATE_LIMIT_FAIL_FAST_SECS: f64 = 120.0;

/// How long to wait for Google to finish processing the uploaded video
const FILE_PROCESSING_TIMEOUT_SECONDS: u64 = 180;

/// The SDK uploaded files in 8 MB chunks
const UPLOAD_CHUNK: usize = 8 * 1024 * 1024;

/// A user-presentable failure (the Python app's GeminiTimingError).
#[derive(Debug)]
pub struct GeminiError(pub String);

impl std::fmt::Display for GeminiError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// An HTTP error answer from the API (the SDK's APIError).
#[derive(Debug)]
pub struct ApiError {
    pub code: u16,
    pub message: String,
    /// Optional server-requested wait in seconds (from `Retry-After` header, `RetryInfo`, or error message).
    pub retry_after_secs: Option<f64>,
}

// ---------------------------------------------------------------- cost

fn int_field(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

/// Cost of one request from Gemini's usage metadata (same keys, order and arithmetic as the Python dict).
pub fn compute_cost(usage: &Value) -> Map<String, Value> {
    let input_tokens = int_field(usage, "promptTokenCount");
    // `promptTokenCount` includes tokens served from implicit cache (`cachedContentTokenCount`).
    let cached_input_tokens = int_field(usage, "cachedContentTokenCount").clamp(0, input_tokens);
    let uncached_input_tokens = input_tokens - cached_input_tokens;
    let answer_tokens = int_field(usage, "candidatesTokenCount");
    let thinking_tokens = int_field(usage, "thoughtsTokenCount");
    // Thinking is billed as output. Trust Gemini's own total when it reports more than the parts add up to.
    let total_tokens = int_field(usage, "totalTokenCount");
    let output_tokens = (answer_tokens + thinking_tokens).max(total_tokens - input_tokens);

    let mut by_modality = Map::new();
    if let Some(Value::Array(details)) = usage.get("promptTokensDetails") {
        for d in details {
            let name = d
                .get("modality")
                .and_then(Value::as_str)
                .unwrap_or("None")
                .to_lowercase();
            let count = int_field(d, "tokenCount");
            let prev = by_modality.get(&name).and_then(Value::as_i64).unwrap_or(0);
            by_modality.insert(name, json!(prev + count));
        }
    }
    let input_cost = uncached_input_tokens as f64 / 1_000_000.0 * INPUT_PRICE_PER_MILLION
        + cached_input_tokens as f64 / 1_000_000.0 * CACHED_INPUT_PRICE_PER_MILLION;
    let output_cost = output_tokens as f64 / 1_000_000.0 * OUTPUT_PRICE_PER_MILLION;
    let mut cost = Map::new();
    cost.insert("model".into(), json!(GEMINI_MODEL));
    cost.insert("input_tokens".into(), json!(input_tokens));
    cost.insert(
        "input_tokens_by_modality".into(),
        Value::Object(by_modality),
    );
    cost.insert(
        "output_tokens".into(),
        json!(output_tokens - thinking_tokens),
    );
    cost.insert("thinking_tokens".into(), json!(thinking_tokens));
    cost.insert(
        "input_price_per_million".into(),
        json!(INPUT_PRICE_PER_MILLION),
    );
    cost.insert(
        "output_price_per_million".into(),
        json!(OUTPUT_PRICE_PER_MILLION),
    );
    cost.insert("price_valid_through".into(), Value::Null);
    cost.insert("input_cost_usd".into(), json!(input_cost));
    cost.insert("output_cost_usd".into(), json!(output_cost));
    cost.insert("total_cost_usd".into(), json!(input_cost + output_cost));
    cost
}

// ---------------------------------------------------------------- errors

pub fn api_key() -> Result<String, GeminiError> {
    crate::config::api_key(&API_KEY_VARS).ok_or_else(|| {
        GeminiError(format!(
            "לא נמצא מפתח API של Gemini. הוסף את {} לקובץ .env והפעל מחדש את האפליקציה.",
            API_KEY_VARS[0]
        ))
    })
}

/// "Please retry in 12h7m28.7s" from Google's quota error, as Hebrew text ("12 שעות ו-7 דקות"); "" if absent.
fn retry_hint(detail: &str) -> String {
    let re = regex::Regex::new(r"retry in (?:(\d+)h)?(?:(\d+)m)?(?:[\d.]+s)?").unwrap();
    let Some(c) = re.captures(detail) else {
        return String::new();
    };
    if c.get(1).is_none() && c.get(2).is_none() {
        return String::new();
    }
    let hours: u64 = c.get(1).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
    let minutes: u64 = c.get(2).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(format!("{} שעות", hours));
    }
    if minutes > 0 {
        parts.push(format!("{} דקות", minutes));
    }
    parts.join(" ו-")
}

/// Parse a duration like "28s", "28.7s", or "1m15.5s" into seconds.
fn parse_retry_delay_str(s: &str) -> Option<f64> {
    let trimmed = s.trim();
    if let Ok(secs) = trimmed.parse::<f64>() {
        return (secs.is_finite() && secs >= 0.0).then_some(secs);
    }
    let re = regex::Regex::new(r"(?:(\d+)h)?(?:(\d+)m)?(?:([\d.]+)s)").unwrap();
    let c = re.captures(trimmed)?;
    let hours: f64 = c
        .get(1)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0.0);
    let mins: f64 = c
        .get(2)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0.0);
    let secs: f64 = c
        .get(3)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0.0);
    let total = hours * 3600.0 + mins * 60.0 + secs;
    (total.is_finite() && total > 0.0).then_some(total)
}

/// Extract server-suggested retry delay from Google's error message ("Please retry in 28.7s" / "12h7m28.7s").
fn parse_retry_after_from_message(detail: &str) -> Option<f64> {
    let re = regex::Regex::new(r"(?i)retry in ((?:\d+h)?(?:\d+m)?(?:[\d.]+s)?)").unwrap();
    let cap = re.captures(detail)?;
    let raw = cap.get(1)?.as_str();
    if raw.is_empty() {
        return None;
    }
    // Handle forms like "12h7m" without trailing seconds as well
    if let Some(secs) = parse_retry_delay_str(raw) {
        return Some(secs);
    }
    let hm = regex::Regex::new(r"(?:(\d+)h)?(?:(\d+)m)?").unwrap();
    let c = hm.captures(raw)?;
    let hours: f64 = c
        .get(1)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0.0);
    let mins: f64 = c
        .get(2)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0.0);
    let total = hours * 3600.0 + mins * 60.0;
    (total > 0.0).then_some(total)
}

/// True when a 429 error indicates hard daily / free-tier quota exhaustion where short retries cannot help.
fn is_non_retryable_quota(api: &ApiError) -> bool {
    if api.code != 429 {
        return false;
    }
    let lower = api.message.to_lowercase();
    if lower.contains("free_tier")
        || lower.contains("perday")
        || lower.contains("per_day")
        || lower.contains("requests per day")
        || lower.contains("daily")
    {
        return true;
    }
    api.retry_after_secs
        .is_some_and(|s| s.is_finite() && s >= RATE_LIMIT_FAIL_FAST_SECS)
}

/// Lightweight lock-free jitter in `0..=max_ms` so concurrent batch workers hitting 429 desynchronize.
fn jitter_ms(max_ms: u64) -> u64 {
    if max_ms == 0 {
        return 0;
    }
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let mut x = nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    x % (max_ms + 1)
}

/// Describe a Gemini API failure in Hebrew, without ever echoing the API key.
pub fn friendly_api_error(error: &ApiError, key: &str) -> GeminiError {
    let code = error.code;
    let detail = error.message.replace(key, "***");
    if matches!(code, 400 | 401 | 403) && detail.to_lowercase().contains("api key") {
        return GeminiError("מפתח ה-API של Gemini לא תקין. בדוק את הערך ב-.env.".into());
    }
    if code == 403 {
        return GeminiError(format!(
            "אין הרשאה לשימוש ב-Gemini עם המפתח הזה: {}",
            detail
        ));
    }
    if code == 429 {
        crate::log::warn(&format!("Gemini HTTP 429 (giving up): {}", detail));
        let retry = retry_hint(&detail);
        let again = if retry.is_empty() {
            " נסה שוב מאוחר יותר.".to_string()
        } else {
            format!(" אפשר לנסות שוב בעוד {}.", retry)
        };
        let limit = regex::Regex::new(r"limit: (\d+)")
            .unwrap()
            .captures(&detail)
            .map(|c| c[1].to_string());
        if detail.contains("free_tier") {
            let quota = limit
                .map(|l| format!(" ({} בקשות ביום למודל)", l))
                .unwrap_or_default();
            return GeminiError(format!(
                "חרגת ממכסת הבקשות של החשבון החינמי ב-Google AI Studio{}.{}",
                quota, again
            ));
        }
        return GeminiError(format!("חריגה ממכסת השימוש של Gemini.{}", again));
    }
    if matches!(code, 500 | 502 | 503 | 504) {
        return GeminiError("השירות של Gemini עמוס כרגע. נסה שוב בעוד רגע.".into());
    }
    GeminiError(format!("שגיאה מ-Gemini ({}): {}", code, detail))
}

/// Network failures (no HTTP answer) reported the same way.
fn network_error(e: reqwest::Error, key: &str) -> GeminiError {
    GeminiError(format!(
        "לא ניתן להתחבר ל-Gemini: {}",
        e.to_string().replace(key, "***")
    ))
}

// ---------------------------------------------------------------- mime types (Python's mimetypes.guess_type)

fn splitext(name: &str) -> (&str, &str) {
    let base_start = name.rfind(['/', '\\']).map_or(0, |i| i + 1);
    let base = &name[base_start..];
    let leading_dots = base.len() - base.trim_start_matches('.').len();
    match base[leading_dots..].rfind('.') {
        Some(dot) => {
            let at = base_start + leading_dots + dot;
            (&name[..at], &name[at..])
        }
        None => (name, ""),
    }
}

/// Mime type the SDK would have sent for this file name (None: the SDK refused to upload it).
pub fn guess_mime_type(file_name: &str) -> Option<&'static str> {
    let mut path = file_name.to_string();
    let (mut base, mut ext) = {
        let (b, e) = splitext(&path);
        (b.to_string(), e.to_string())
    };
    while let Some((_, to)) = MIME_SUFFIX_MAP
        .iter()
        .find(|(from, _)| *from == ext.to_lowercase())
    {
        path = format!("{}{}", base, to);
        let (b, e) = splitext(&path);
        base = b.to_string();
        ext = e.to_string();
    }
    if MIME_ENCODINGS_MAP.contains(&ext.as_str()) {
        let (b, e) = splitext(&base);
        ext = e.to_string();
        let _ = b;
    }
    let ext = ext.to_lowercase();
    MIME_TYPES.iter().find(|(e, _)| *e == ext).map(|(_, t)| *t)
}

// ---------------------------------------------------------------- client

pub struct UploadedFile {
    pub name: String,
    pub uri: String,
    pub mime_type: String,
    pub state: Option<String>,
}

pub struct Client {
    http: reqwest::Client,
    key: String,
    base: String,
    rate_limit_base_ms: u64,
    busy_base_ms: u64,
}

fn user_agent() -> String {
    format!("sing-along-studio/{}", env!("CARGO_PKG_VERSION"))
}

impl Client {
    pub fn new(key: String) -> Client {
        // GOOGLE_GEMINI_BASE_URL is honored as the SDK did (used to test against a stand-in server)
        let base = std::env::var("GOOGLE_GEMINI_BASE_URL")
            .ok()
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| "https://generativelanguage.googleapis.com".into());
        Self::new_at(base, key)
    }

    pub(crate) fn new_at(base: String, key: String) -> Client {
        #[cfg(test)]
        let (rate_limit_base_ms, busy_base_ms) = std::env::var("GEMINI_TEST_RETRY_BASE_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(|ms| (ms, ms))
            .unwrap_or((RATE_LIMIT_BASE_DELAY_MS, BUSY_RETRY_DELAY_SECONDS * 1000));
        #[cfg(not(test))]
        let (rate_limit_base_ms, busy_base_ms) =
            (RATE_LIMIT_BASE_DELAY_MS, BUSY_RETRY_DELAY_SECONDS * 1000);

        let http = reqwest::Client::builder()
            .user_agent(user_agent())
            .build()
            .expect("HTTP client");
        Client {
            http,
            key,
            base: base.trim_end_matches('/').to_string(),
            rate_limit_base_ms,
            busy_base_ms,
        }
    }

    #[cfg(test)]
    pub(crate) fn new_at_with_retry_base(
        base: String,
        key: String,
        rate_limit_base_ms: u64,
        busy_base_ms: u64,
    ) -> Client {
        let mut c = Self::new_at(base, key);
        c.rate_limit_base_ms = rate_limit_base_ms;
        c.busy_base_ms = busy_base_ms;
        c
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    fn retry_delay(&self, api: &ApiError, attempt: u32, target: &str) -> Option<Duration> {
        if api.code >= 500 && attempt < BUSY_RETRIES {
            let ms = self.busy_base_ms.saturating_mul(attempt as u64 + 1);
            let delay = Duration::from_millis(ms);
            crate::log::warn(&format!(
                "Gemini HTTP {} on {} (attempt {}/{}), retrying in {:.1}s",
                api.code,
                target,
                attempt + 1,
                BUSY_RETRIES,
                delay.as_secs_f64()
            ));
            return Some(delay);
        }
        if api.code == 429 && attempt < RATE_LIMIT_RETRIES && !is_non_retryable_quota(api) {
            let exp_ms = self
                .rate_limit_base_ms
                .saturating_mul(1u64 << attempt.min(10))
                .min(RATE_LIMIT_MAX_DELAY_MS);
            let hint_ms = api
                .retry_after_secs
                .filter(|s| s.is_finite() && *s > 0.0)
                .map(|s| {
                    if self.rate_limit_base_ms < 100 {
                        // Fast-test mode: keep hint proportional so unit tests don't sleep tens of seconds
                        self.rate_limit_base_ms
                    } else {
                        ((s * 1000.0).ceil() as u64).min(RATE_LIMIT_MAX_DELAY_MS)
                    }
                })
                .unwrap_or(0);
            let base_ms = exp_ms.max(hint_ms);
            let jitter = if self.rate_limit_base_ms >= 100 {
                jitter_ms((base_ms / 4).clamp(250, 3_000))
            } else {
                0
            };
            let delay = Duration::from_millis(base_ms.saturating_add(jitter));
            let redacted = api.message.replace(&self.key, "***");
            crate::log::warn(&format!(
                "Gemini HTTP 429 on {} (attempt {}/{}), retrying in {:.1}s: {}",
                target,
                attempt + 1,
                RATE_LIMIT_RETRIES,
                delay.as_secs_f64(),
                redacted
            ));
            return Some(delay);
        }
        None
    }

    async fn api_error(response: reqwest::Response) -> ApiError {
        let code = response.status().as_u16();
        let status_text = response
            .status()
            .canonical_reason()
            .unwrap_or("")
            .to_string();
        let header_retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_retry_delay_str);
        let body = response.text().await.unwrap_or_default();
        let parsed: Option<Value> = serde_json::from_str(&body).ok();
        let err = parsed
            .as_ref()
            .and_then(|v| v.get("error"))
            .cloned()
            .or(parsed.clone());
        let details_retry_after = err
            .as_ref()
            .and_then(|e| e.get("details"))
            .and_then(Value::as_array)
            .and_then(|details| {
                details.iter().find_map(|d| {
                    let is_retry_info = d
                        .get("@type")
                        .and_then(Value::as_str)
                        .is_some_and(|t| t.ends_with("RetryInfo"));
                    if !is_retry_info {
                        return None;
                    }
                    d.get("retryDelay")
                        .and_then(Value::as_str)
                        .and_then(parse_retry_delay_str)
                })
            });
        let message = err
            .as_ref()
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .map(String::from);
        let status = err
            .as_ref()
            .and_then(|e| e.get("status"))
            .and_then(Value::as_str)
            .unwrap_or(&status_text)
            .to_string();
        let message = message
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| format!("{} {}. {}", code, status, body));
        let retry_after_secs = header_retry_after
            .or(details_retry_after)
            .or_else(|| parse_retry_after_from_message(&message));
        ApiError {
            code,
            message,
            retry_after_secs,
        }
    }

    async fn send_json(
        &self,
        method: reqwest::Method,
        url: &str,
        body: Option<&Value>,
    ) -> Result<Result<Value, ApiError>, reqwest::Error> {
        let mut req = self
            .http
            .request(method, url)
            .header("x-goog-api-key", &self.key)
            .header("Content-Type", "application/json");
        if let Some(b) = body {
            req = req.body(py::json_dumps(b));
        }
        let response = req.send().await?;
        if !response.status().is_success() {
            return Ok(Err(Self::api_error(response).await));
        }
        let text = response.text().await?;
        Ok(Ok(serde_json::from_str(&text).unwrap_or(Value::Null)))
    }

    /// generate_content, retrying with backoff on transient rate limits (429) and server busy errors (5xx).
    pub async fn generate_content(&self, body: &Value) -> Result<Value, GeminiError> {
        self.generate_content_with(GEMINI_MODEL, body).await
    }

    /// The same for another model (the image model).
    pub async fn generate_content_with(
        &self,
        model: &str,
        body: &Value,
    ) -> Result<Value, GeminiError> {
        let url = format!("{}/v1beta/models/{}:generateContent", self.base, model);
        let mut attempt = 0;
        loop {
            match self
                .send_json(reqwest::Method::POST, &url, Some(body))
                .await
            {
                Err(e) => return Err(network_error(e, &self.key)),
                Ok(Ok(v)) => return Ok(v),
                Ok(Err(api)) => {
                    if let Some(delay) = self.retry_delay(&api, attempt, model) {
                        tokio::time::sleep(delay).await;
                        attempt += 1;
                    } else {
                        return Err(friendly_api_error(&api, &self.key));
                    }
                }
            }
        }
    }

    fn file_info(v: &Value) -> UploadedFile {
        let f = v.get("file").unwrap_or(v);
        let s = |k: &str| f.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        UploadedFile {
            name: s("name"),
            uri: s("uri"),
            mime_type: s("mimeType"),
            state: f.get("state").and_then(Value::as_str).map(String::from),
        }
    }

    /// Upload a file with the resumable protocol, in 8 MB chunks (as files.upload did).
    pub async fn upload(&self, path: &Path, mime_type: &str) -> Result<UploadedFile, GeminiError> {
        let data = tokio::fs::read(path)
            .await
            .map_err(|e| GeminiError(e.to_string()))?;
        let size = data.len();
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let headers = |req: reqwest::RequestBuilder| {
            req.header("x-goog-api-key", &self.key)
                .header("Content-Type", "application/json")
                .header("X-Goog-Upload-Protocol", "resumable")
                .header("X-Goog-Upload-Header-Content-Length", size.to_string())
                .header("X-Goog-Upload-Header-Content-Type", mime_type)
                .header("X-Goog-Upload-File-Name", file_name.clone())
        };
        let start_body = json!({"file": {"mime_type": mime_type, "size_bytes": size}});
        let start_body_str = py::json_dumps(&start_body);
        let mut start_attempt = 0;
        let response = loop {
            let r = headers(self.http.post(format!("{}/upload/v1beta/files", self.base)))
                .header("X-Goog-Upload-Command", "start")
                .body(start_body_str.clone())
                .send()
                .await
                .map_err(|e| network_error(e, &self.key))?;
            if r.status().is_success() {
                break r;
            }
            let api = Self::api_error(r).await;
            if let Some(delay) = self.retry_delay(&api, start_attempt, "files.upload") {
                tokio::time::sleep(delay).await;
                start_attempt += 1;
            } else {
                return Err(friendly_api_error(&api, &self.key));
            }
        };
        let upload_url = response
            .headers()
            .get("x-goog-upload-url")
            .and_then(|v| v.to_str().ok())
            .map(String::from)
            .ok_or_else(|| GeminiError("Failed to create file. Upload URL did not returned from the create file request.".into()))?;

        let mut offset = 0usize;
        let mut last: reqwest::Response;
        loop {
            let chunk = &data[offset..(offset + UPLOAD_CHUNK).min(size)];
            let command = if offset + chunk.len() >= size {
                "upload, finalize"
            } else {
                "upload"
            };
            let mut tries = 0;
            let response = loop {
                let r = headers(self.http.post(&upload_url))
                    .header("X-Goog-Upload-Command", command)
                    .header("X-Goog-Upload-Offset", offset.to_string())
                    .body(chunk.to_vec())
                    .send()
                    .await
                    .map_err(|e| network_error(e, &self.key))?;
                if r.headers().contains_key("x-goog-upload-status") || tries >= 3 {
                    break r;
                }
                tries += 1;
                tokio::time::sleep(Duration::from_secs(1 << tries)).await;
            };
            offset += chunk.len();
            let status = response
                .headers()
                .get("x-goog-upload-status")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            last = response;
            if status != "active" || offset >= size {
                break;
            }
        }
        let response = last;
        if !response.status().is_success() {
            return Err(friendly_api_error(
                &Self::api_error(response).await,
                &self.key,
            ));
        }
        let status = response
            .headers()
            .get("x-goog-upload-status")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if status != "final" {
            return Err(GeminiError(
                "Failed to upload file: Upload status is not finalized.".into(),
            ));
        }
        let text = response
            .text()
            .await
            .map_err(|e| network_error(e, &self.key))?;
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        Ok(Self::file_info(&v))
    }

    pub async fn get_file(&self, name: &str) -> Result<UploadedFile, GeminiError> {
        let url = format!("{}/v1beta/{}", self.base, name);
        let mut attempt = 0;
        loop {
            match self.send_json(reqwest::Method::GET, &url, None).await {
                Err(e) => return Err(network_error(e, &self.key)),
                Ok(Ok(v)) => return Ok(Self::file_info(&v)),
                Ok(Err(api)) => {
                    if let Some(delay) = self.retry_delay(&api, attempt, "files.get") {
                        tokio::time::sleep(delay).await;
                        attempt += 1;
                    } else {
                        return Err(friendly_api_error(&api, &self.key));
                    }
                }
            }
        }
    }

    pub async fn delete_file(&self, name: &str) {
        let _ = self
            .send_json(
                reqwest::Method::DELETE,
                &format!("{}/v1beta/{}", self.base, name),
                None,
            )
            .await;
    }

    /// Google processes an uploaded file before it can be used; poll until it is ready.
    pub async fn wait_until_active(
        &self,
        mut file: UploadedFile,
    ) -> Result<UploadedFile, GeminiError> {
        let deadline =
            std::time::Instant::now() + Duration::from_secs(FILE_PROCESSING_TIMEOUT_SECONDS);
        while file.state.as_deref() == Some("PROCESSING") {
            if std::time::Instant::now() > deadline {
                return Err(GeminiError(
                    "Google לא סיים לעבד את הקובץ בזמן. נסה שוב.".into(),
                ));
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            file = self.get_file(&file.name).await?;
        }
        if file.state.as_deref() == Some("FAILED") {
            return Err(GeminiError("Google לא הצליח לעבד את הקובץ.".into()));
        }
        Ok(file)
    }
}

/// The answer's text, as the SDK's response.text: all text parts of the first candidate except thoughts; None if none.
pub fn response_text(response: &Value) -> Option<String> {
    let parts = response
        .get("candidates")?
        .get(0)?
        .get("content")?
        .get("parts")?
        .as_array()?;
    let mut text = String::new();
    let mut any = false;
    for p in parts {
        if let Some(t) = p.get("text").and_then(Value::as_str) {
            if p.get("thought").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            any = true;
            text.push_str(t);
        }
    }
    any.then_some(text)
}

/// A function call requested by Gemini in a model turn.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionCall {
    pub name: String,
    pub args: Value,
    pub id: Option<String>,
    pub thought_signature: Option<String>,
}

/// Extract all `functionCall` parts from the first candidate (preserving optional `id` and `thoughtSignature`).
pub fn response_function_calls(response: &Value) -> Vec<FunctionCall> {
    let Some(parts) = response
        .get("candidates")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("content"))
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for p in parts {
        let Some(fc) = p.get("functionCall") else {
            continue;
        };
        let Some(name) = fc.get("name").and_then(Value::as_str) else {
            continue;
        };
        let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
        let id = fc.get("id").and_then(Value::as_str).map(String::from);
        let thought_signature = p
            .get("thoughtSignature")
            .and_then(Value::as_str)
            .map(String::from);
        out.push(FunctionCall {
            name: name.to_string(),
            args,
            id,
            thought_signature,
        });
    }
    out
}

/// Return the raw `candidates[0].content` turn (ensuring `"role": "model"`), preserving `thoughtSignature` and all
/// parts required by Gemini multi-turn function calling.
pub fn response_model_content(response: &Value) -> Option<Value> {
    let mut content = response.get("candidates")?.get(0)?.get("content")?.clone();
    if let Some(obj) = content.as_object_mut() {
        obj.entry("role".to_string())
            .or_insert_with(|| json!("model"));
    }
    Some(content)
}

/// A request's contents as the SDK built them from a list of strings and uploaded files: one user turn.
pub enum Part<'a> {
    Text(String),
    File(&'a UploadedFile),
}

/// Build a single `user` turn object (`{"role": "user", "parts": [...]}`).
pub fn user_turn(parts: &[Part]) -> Value {
    let parts: Vec<Value> = parts
        .iter()
        .map(|p| match p {
            Part::Text(t) => json!({"text": t}),
            Part::File(f) => json!({"fileData": {"file_uri": f.uri, "mime_type": f.mime_type}}),
        })
        .collect();
    json!({"parts": parts, "role": "user"})
}

pub fn user_contents(parts: &[Part]) -> Value {
    json!([user_turn(parts)])
}

/// Build a `user` turn carrying one or more `functionResponse` parts (plus optional extra parts such as newly
/// uploaded audio files returned after a tool swaps or trims audio).
pub fn function_response_turn(
    responses: &[(&str, Value, Option<&str>)],
    extra_parts: &[Part],
) -> Value {
    let mut parts: Vec<Value> = responses
        .iter()
        .map(|(name, response, id)| {
            let mut fr = Map::new();
            fr.insert("name".into(), json!(name));
            fr.insert("response".into(), response.clone());
            if let Some(call_id) = id {
                fr.insert("id".into(), json!(call_id));
            }
            json!({"functionResponse": Value::Object(fr)})
        })
        .collect();
    for p in extra_parts {
        match p {
            Part::Text(t) => parts.push(json!({"text": t})),
            Part::File(f) => parts.push(json!({
                "fileData": {"file_uri": f.uri, "mime_type": f.mime_type}
            })),
        }
    }
    json!({"parts": parts, "role": "user"})
}

/// Replace ephemeral `fileData` parts inside stored conversation turns with lightweight text markers once a run
/// finishes and deletes its uploaded files from the Gemini File API, so subsequent conversational retry rounds never
/// reference expired/deleted file URIs.
pub fn strip_file_data_from_turns(turns: &mut [Value]) {
    for turn in turns.iter_mut() {
        let Some(parts) = turn.get_mut("parts").and_then(Value::as_array_mut) else {
            continue;
        };
        for part in parts.iter_mut() {
            if let Some(fd) = part.get("fileData") {
                let mime = fd
                    .get("mime_type")
                    .or_else(|| fd.get("mimeType"))
                    .and_then(Value::as_str)
                    .unwrap_or("audio");
                *part = json!({
                    "text": format!("[Earlier {} attachment removed after run ended; current audio is attached below if needed]", mime)
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_types_match_python() {
        assert_eq!(guess_mime_type("video.mp4"), Some("video/mp4"));
        assert_eq!(guess_mime_type("karaoke.m4a"), Some("audio/mp4"));
        assert_eq!(guess_mime_type("singer.mp3"), Some("audio/mpeg"));
        assert_eq!(guess_mime_type("karaoke.MP3"), Some("audio/mpeg"));
        assert_eq!(guess_mime_type("karaoke.flac"), Some("audio/x-flac"));
        assert_eq!(guess_mime_type("karaoke.mpga"), None);
        assert_eq!(guess_mime_type(".mp3"), None);
    }

    #[test]
    fn retry_hint_matches_python() {
        assert_eq!(
            retry_hint("Please retry in 12h7m28.7s."),
            "12 שעות ו-7 דקות"
        );
        assert_eq!(retry_hint("Please retry in 28.7s."), "");
    }

    #[test]
    fn extracts_function_calls_and_preserves_thought_signature() {
        let resp = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        {"text": "thinking...", "thought": true},
                        {
                            "functionCall": {
                                "id": "call_1",
                                "name": "trim_audio",
                                "args": {"target": "singer", "from_seconds": 18.5}
                            },
                            "thoughtSignature": "sig_abc123"
                        }
                    ]
                }
            }]
        });
        let calls = response_function_calls(&resp);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "trim_audio");
        assert_eq!(calls[0].id.as_deref(), Some("call_1"));
        assert_eq!(calls[0].thought_signature.as_deref(), Some("sig_abc123"));
        assert_eq!(calls[0].args["from_seconds"], json!(18.5));

        let model_turn = response_model_content(&resp).unwrap();
        assert_eq!(model_turn["role"], json!("model"));
        assert_eq!(
            model_turn["parts"][1]["thoughtSignature"],
            json!("sig_abc123")
        );
    }

    #[test]
    fn function_response_and_file_stripping_work() {
        let f = UploadedFile {
            name: "files/1".into(),
            uri: "https://mock/files/1".into(),
            mime_type: "audio/mpeg".into(),
            state: Some("ACTIVE".into()),
        };
        let mut turns = vec![
            user_turn(&[Part::File(&f), Part::Text("inspect".into())]),
            function_response_turn(
                &[("switch_video", json!({"ok": true}), Some("call_2"))],
                &[Part::File(&f)],
            ),
        ];
        assert_eq!(
            turns[1]["parts"][0]["functionResponse"]["id"],
            json!("call_2")
        );
        assert_eq!(
            turns[1]["parts"][1]["fileData"]["file_uri"],
            json!("https://mock/files/1")
        );

        strip_file_data_from_turns(&mut turns);
        assert!(turns[0]["parts"][0].get("fileData").is_none());
        assert!(turns[0]["parts"][0]["text"]
            .as_str()
            .unwrap()
            .contains("audio/mpeg"));
        assert!(turns[1]["parts"][1].get("fileData").is_none());
    }

    #[test]
    fn compute_cost_matches_gemini_helium_price_list() {
        let usage = json!({
            "promptTokenCount": 100_000,
            "candidatesTokenCount": 2_000,
            "thoughtsTokenCount": 8_000,
            "totalTokenCount": 110_000,
            "promptTokensDetails": [
                {"modality": "TEXT", "tokenCount": 20_000},
                {"modality": "AUDIO", "tokenCount": 80_000}
            ]
        });
        let c = compute_cost(&usage);
        assert_eq!(c["model"], json!("gemini-helium"));
        assert_eq!(c["input_tokens"], json!(100_000));
        assert_eq!(c["output_tokens"], json!(2_000));
        assert_eq!(c["thinking_tokens"], json!(8_000));
        assert_eq!(c["input_price_per_million"], json!(1.50));
        assert_eq!(c["output_price_per_million"], json!(7.50));
        assert_eq!(c["price_valid_through"], Value::Null);
        // 100k * $1.50/1M = $0.15; (2k + 8k) * $7.50/1M = $0.075
        assert!((c["input_cost_usd"].as_f64().unwrap() - 0.15).abs() < 1e-12);
        assert!((c["output_cost_usd"].as_f64().unwrap() - 0.075).abs() < 1e-12);
        assert!((c["total_cost_usd"].as_f64().unwrap() - 0.225).abs() < 1e-12);
    }

    #[test]
    fn compute_cost_discounts_implicit_cached_input() {
        let usage = json!({
            "promptTokenCount": 100_000,
            "cachedContentTokenCount": 80_000,
            "candidatesTokenCount": 1_000,
            "thoughtsTokenCount": 1_000,
            "totalTokenCount": 102_000
        });
        let c = compute_cost(&usage);
        // 20k * $1.50/1M = $0.03 + 80k * $0.075/1M = $0.006 -> $0.036
        assert!((c["input_cost_usd"].as_f64().unwrap() - 0.036).abs() < 1e-12);
        // 2k * $7.50/1M = $0.015
        assert!((c["output_cost_usd"].as_f64().unwrap() - 0.015).abs() < 1e-12);
        assert!((c["total_cost_usd"].as_f64().unwrap() - 0.051).abs() < 1e-12);
    }

    #[test]
    fn parses_retry_delay_and_non_retryable_quota() {
        assert_eq!(parse_retry_delay_str("28s"), Some(28.0));
        assert_eq!(parse_retry_delay_str("28.7s"), Some(28.7));
        assert_eq!(parse_retry_delay_str("1m15s"), Some(75.0));
        assert_eq!(
            parse_retry_after_from_message("Quota exceeded. Please retry in 28.7s."),
            Some(28.7)
        );
        assert_eq!(
            parse_retry_after_from_message("Please retry in 12h7m28.7s."),
            Some(12.0 * 3600.0 + 7.0 * 60.0 + 28.7)
        );

        assert!(!is_non_retryable_quota(&ApiError {
            code: 429,
            message: "Resource exhausted (RPM). Please retry in 12s.".into(),
            retry_after_secs: Some(12.0),
        }));
        assert!(is_non_retryable_quota(&ApiError {
            code: 429,
            message: "Quota exceeded for free_tier.".into(),
            retry_after_secs: Some(5.0),
        }));
        assert!(is_non_retryable_quota(&ApiError {
            code: 429,
            message: "GenerateRequestsPerDayPerProjectPerModel exceeded".into(),
            retry_after_secs: None,
        }));
        assert!(is_non_retryable_quota(&ApiError {
            code: 429,
            message: "Quota exceeded. Please retry in 12h7m28.7s.".into(),
            retry_after_secs: Some(12.0 * 3600.0 + 7.0 * 60.0 + 28.7),
        }));
    }

    #[tokio::test]
    async fn retries_transient_429_with_backoff_and_succeeds() {
        use axum::http::{HeaderMap, StatusCode};
        use axum::routing::post;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let hits = Arc::new(AtomicUsize::new(0));
        let app = Router::new().route(
            "/v1beta/models/{model_action}",
            post({
                let hits = hits.clone();
                move || {
                    let hits = hits.clone();
                    async move {
                        let n = hits.fetch_add(1, Ordering::SeqCst);
                        let mut headers = HeaderMap::new();
                        if n == 0 {
                            let body = json!({
                                "error": {
                                    "code": 429,
                                    "status": "RESOURCE_EXHAUSTED",
                                    "message": "Too many requests (TPM). Please retry in 3.2s.",
                                    "details": [{
                                        "@type": "type.googleapis.com/google.rpc.RetryInfo",
                                        "retryDelay": "4s"
                                    }]
                                }
                            })
                            .to_string();
                            return (StatusCode::TOO_MANY_REQUESTS, headers, body);
                        }
                        if n == 1 {
                            headers.insert("retry-after", "2".parse().unwrap());
                            let body = json!({
                                "error": {
                                    "code": 429,
                                    "status": "RESOURCE_EXHAUSTED",
                                    "message": "Rate limit exceeded"
                                }
                            })
                            .to_string();
                            return (StatusCode::TOO_MANY_REQUESTS, headers, body);
                        }
                        (
                            StatusCode::OK,
                            headers,
                            json!({"candidates": [{"content": {"parts": [{"text": "ok"}]}}]})
                                .to_string(),
                        )
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = Client::new_at_with_retry_base(base, "test-key".into(), 1, 1);
        let resp = client
            .generate_content(&json!({"contents": []}))
            .await
            .expect("should succeed after transient 429 retries");
        assert_eq!(response_text(&resp).as_deref(), Some("ok"));
        assert_eq!(hits.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn fails_fast_on_free_tier_or_daily_429() {
        use axum::http::StatusCode;
        use axum::routing::post;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let hits = Arc::new(AtomicUsize::new(0));
        let app = Router::new().route(
            "/v1beta/models/{model_action}",
            post({
                let hits = hits.clone();
                move || {
                    let hits = hits.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::TOO_MANY_REQUESTS,
                            json!({
                                "error": {
                                    "code": 429,
                                    "status": "RESOURCE_EXHAUSTED",
                                    "message": "Quota exceeded for metric free_tier (limit: 20). Please retry in 12h7m28.7s."
                                }
                            })
                            .to_string(),
                        )
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = Client::new_at_with_retry_base(base, "test-key".into(), 1, 1);
        let err = client
            .generate_content(&json!({"contents": []}))
            .await
            .expect_err("free_tier daily quota should fail fast");
        assert!(err.0.contains("החינמי"));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn exhausts_429_retries_and_returns_friendly_error() {
        use axum::http::StatusCode;
        use axum::routing::post;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let hits = Arc::new(AtomicUsize::new(0));
        let app = Router::new().route(
            "/v1beta/models/{model_action}",
            post({
                let hits = hits.clone();
                move || {
                    let hits = hits.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::TOO_MANY_REQUESTS,
                            json!({
                                "error": {
                                    "code": 429,
                                    "status": "RESOURCE_EXHAUSTED",
                                    "message": "Resource exhausted (RPM burst)"
                                }
                            })
                            .to_string(),
                        )
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = Client::new_at_with_retry_base(base, "test-key".into(), 1, 1);
        let err = client
            .generate_content(&json!({"contents": []}))
            .await
            .expect_err("persistent 429 should fail after exhausting retries");
        assert_eq!(err.0, "חריגה ממכסת השימוש של Gemini. נסה שוב מאוחר יותר.");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            (1 + RATE_LIMIT_RETRIES) as usize
        );
    }

    #[tokio::test]
    async fn thinking_config_with_default_honors_caller_default() {
        let _env_guard = crate::TEST_ENV_LOCK.lock().await;
        let prev = std::env::var("GEMINI_THINKING_LEVEL").ok();
        std::env::remove_var("GEMINI_THINKING_LEVEL");
        assert_eq!(
            thinking_config_with_default("low"),
            json!({"thinking_level": "LOW"})
        );
        assert_eq!(
            thinking_config_with_default("medium"),
            json!({"thinking_level": "MEDIUM"})
        );
        assert_eq!(thinking_config(), json!({"thinking_level": "HIGH"}));
        if let Some(v) = prev {
            std::env::set_var("GEMINI_THINKING_LEVEL", v);
        }
    }
}
