//! Localhost-only Streamable HTTP MCP server (`http://127.0.0.1:<port>/mcp`, MCP spec 2025-03-26).
//!
//! Runs in both desktop mode (`desktop.rs`) and `--server` mode (`main.rs`) on a constant localhost port
//! (`config::DEFAULT_MCP_PORT` = 8765, overridable via `SINGALONG_MCP_PORT`, or disabled with `0`/`off`).
//! Exposes a focused harvesting & setlist toolset so Antigravity (or any MCP client) can inspect songs,
//! manage hidot (with local image paths), drive single/batch AI song preparation (including pinned local
//! karaoke/singer audio files), and create performances without needing `--server`.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::body::Bytes;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use serde_json::{json, Map, Value};

use crate::batch_prep::{self, BatchItemRequest};
use crate::config;
use crate::jobs;
use crate::live_events::{self, LiveEvent};
use crate::log;
use crate::py;
use crate::song::Song;
use crate::song_agent::{self, PrepareSongRequest, RetrySongRequest};
use crate::storage::{self, NewHidaInput, UpdateHidaInput};

const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";
const SERVER_NAME: &str = "singalong-studio";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_session_id() -> String {
    let stamp = (py::time_now() * 1000.0) as u64;
    let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("singalong-{}-{}", stamp, seq)
}

/// Build the Axum router serving the Streamable HTTP MCP endpoint on `/mcp` (and `/mcp/`).
pub fn router() -> Router {
    Router::new()
        .route("/mcp", any(mcp_endpoint))
        .route("/mcp/", any(mcp_endpoint))
}

/// Spawn the constant-port localhost MCP server on the current Tokio runtime.
/// Never panics or aborts app startup if the port is busy (logs a warning instead).
pub async fn spawn_server() {
    let Some(port) = config::mcp_port() else {
        log::info("Local MCP server is disabled via SINGALONG_MCP_PORT.");
        return;
    };
    let addr = format!("127.0.0.1:{}", port);
    match tokio::net::TcpListener::bind(&addr).await {
        Ok(listener) => {
            log::info(&format!(
                "Local MCP server listening at http://{}/mcp",
                addr
            ));
            tokio::spawn(async move {
                if let Err(e) = axum::serve(listener, router()).await {
                    log::error(&format!("Local MCP server stopped with error: {}", e));
                }
            });
        }
        Err(e) => {
            log::warn(&format!(
                "Local MCP server could not bind to {} ({}); continuing without MCP.",
                addr, e
            ));
        }
    }
}

/// Reject non-localhost browser `Origin` headers to prevent DNS-rebinding / cross-site requests.
fn is_allowed_origin(origin: &str) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
    let Some(rest) = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
    else {
        return false;
    };
    let host_port = rest.split('/').next().unwrap_or("");
    host_port == "localhost"
        || host_port == "127.0.0.1"
        || host_port == "[::1]"
        || host_port.starts_with("localhost:")
        || host_port.starts_with("127.0.0.1:")
        || host_port.starts_with("[::1]:")
}

fn cors_headers(origin: Option<&str>) -> Vec<(header::HeaderName, HeaderValue)> {
    let mut out = vec![
        (
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("POST, DELETE, OPTIONS"),
        ),
        (
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Content-Type, Accept, Mcp-Session-Id, MCP-Protocol-Version"),
        ),
        (
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static("Mcp-Session-Id"),
        ),
    ];
    if let Some(orig) = origin {
        if let Ok(v) = HeaderValue::from_str(orig) {
            out.push((header::ACCESS_CONTROL_ALLOW_ORIGIN, v));
        }
    }
    out
}

async fn mcp_endpoint(method: axum::http::Method, headers: HeaderMap, body: Bytes) -> Response {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    if let Some(ref orig) = origin {
        if !is_allowed_origin(orig) {
            return (
                StatusCode::FORBIDDEN,
                "Forbidden Origin: MCP endpoint accepts localhost connections only",
            )
                .into_response();
        }
    }

    let extra_headers = cors_headers(origin.as_deref());

    match method {
        axum::http::Method::OPTIONS => {
            let mut resp = StatusCode::NO_CONTENT.into_response();
            for (k, v) in extra_headers {
                resp.headers_mut().insert(k, v);
            }
            resp
        }
        axum::http::Method::DELETE => {
            let mut resp = StatusCode::OK.into_response();
            for (k, v) in extra_headers {
                resp.headers_mut().insert(k, v);
            }
            resp
        }
        axum::http::Method::GET => {
            let mut resp = (
                StatusCode::METHOD_NOT_ALLOWED,
                [(header::ALLOW, "POST, DELETE, OPTIONS")],
                "GET SSE stream is not offered; send JSON-RPC requests via POST /mcp",
            )
                .into_response();
            for (k, v) in extra_headers {
                resp.headers_mut().insert(k, v);
            }
            resp
        }
        axum::http::Method::POST => {
            let mut resp = handle_post(body).await;
            for (k, v) in extra_headers {
                resp.headers_mut().insert(k, v);
            }
            resp
        }
        _ => (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "POST, DELETE, OPTIONS")],
            "Method Not Allowed",
        )
            .into_response(),
    }
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        }
    })
}

async fn handle_post(body: Bytes) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            let err = jsonrpc_error(Value::Null, -32700, format!("Parse error: {}", e));
            return (StatusCode::BAD_REQUEST, axum::Json(err)).into_response();
        }
    };

    if let Value::Array(items) = parsed {
        if items.is_empty() {
            let err = jsonrpc_error(Value::Null, -32600, "Invalid Request: empty batch");
            return (StatusCode::BAD_REQUEST, axum::Json(err)).into_response();
        }
        let mut responses = Vec::new();
        let mut session_id: Option<String> = None;
        for item in items {
            let (maybe_resp, maybe_sid) = dispatch_message(item).await;
            if session_id.is_none() {
                session_id = maybe_sid;
            }
            if let Some(resp) = maybe_resp {
                responses.push(resp);
            }
        }
        if responses.is_empty() {
            return StatusCode::ACCEPTED.into_response();
        }
        let mut resp = (StatusCode::OK, axum::Json(Value::Array(responses))).into_response();
        if let Some(sid) = session_id.and_then(|s| HeaderValue::from_str(&s).ok()) {
            resp.headers_mut().insert("Mcp-Session-Id", sid);
        }
        return resp;
    }

    let (maybe_resp, maybe_sid) = dispatch_message(parsed).await;
    let Some(payload) = maybe_resp else {
        return StatusCode::ACCEPTED.into_response();
    };
    let mut resp = (StatusCode::OK, axum::Json(payload)).into_response();
    if let Some(sid) = maybe_sid.and_then(|s| HeaderValue::from_str(&s).ok()) {
        resp.headers_mut().insert("Mcp-Session-Id", sid);
    }
    resp
}

/// MCP tools that invoke the app's paid Gemini API workflows (`song_agent` / `batch_prep`).
/// Hidden and rejected by default so external agents like Antigravity (`agy`) do not incur Gemini API charges
/// unless opted in via `SINGALONG_MCP_GEMINI_TOOLS=1`.
const GEMINI_API_TOOLS: &[&str] = &[
    "prepare_song",
    "prepare_batch",
    "retry_song",
    "control_batch",
];

fn is_gemini_api_tool(name: &str) -> bool {
    GEMINI_API_TOOLS.contains(&name)
}

async fn dispatch_message(msg: Value) -> (Option<Value>, Option<String>) {
    dispatch_message_with_config(msg, config::mcp_gemini_tools_enabled()).await
}

async fn dispatch_message_with_config(
    msg: Value,
    include_gemini_tools: bool,
) -> (Option<Value>, Option<String>) {
    let Some(obj) = msg.as_object() else {
        return (
            Some(jsonrpc_error(
                Value::Null,
                -32600,
                "Invalid Request: expected JSON object",
            )),
            None,
        );
    };
    let id = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        // A JSON-RPC response sent by the client (no method) -> ignore with 202
        if id.is_some() && (obj.contains_key("result") || obj.contains_key("error")) {
            return (None, None);
        }
        return (
            Some(jsonrpc_error(
                id.unwrap_or(Value::Null),
                -32600,
                "Invalid Request: missing method",
            )),
            None,
        );
    };

    // Notifications (no id) require no JSON-RPC response body
    let Some(req_id) = id else {
        return (None, None);
    };

    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

    match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            let negotiated = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
                requested
            } else {
                DEFAULT_PROTOCOL_VERSION
            };
            let sid = next_session_id();
            let instructions = if include_gemini_tools {
                "Controls the local Sing-Along Studio app. Use list_songs/get_song/get_song_assets/list_hidot to inspect existing library entries; use add_hida/update_hida/delete_hida to manage song hidot (riddles) with optional local PNG/JPEG image paths; use fetch_web_page/search_youtube/download_youtube_audio/trim_audio/time_song/choose_timing_source/remove_vocals/save_song to prepare songs with zero Gemini API spend (or prepare_song/prepare_batch to launch the in-app Gemini API pipeline) and poll with get_job_status/get_batch_status; use list_performances/get_performance/create_performance for setlists."
            } else {
                "Controls the local Sing-Along Studio app. Use list_songs/get_song/get_song_assets/list_hidot to inspect existing library entries; use add_hida/update_hida/delete_hida to manage song hidot (riddles) with optional local PNG/JPEG image paths; use fetch_web_page/search_youtube/download_youtube_audio/trim_audio/time_song/choose_timing_source/remove_vocals/save_song (with get_job_status for async vocal removal) to prepare and update songs without Gemini API charges; use list_performances/get_performance/create_performance for setlists. Paid Gemini-backed song preparation tools are disabled by default (set SINGALONG_MCP_GEMINI_TOOLS=1 to expose them)."
            };
            let result = json!({
                "protocolVersion": negotiated,
                "capabilities": {
                    "tools": {
                        "listChanged": false
                    }
                },
                "serverInfo": {
                    "name": SERVER_NAME,
                    "version": SERVER_VERSION
                },
                "instructions": instructions
            });
            (Some(jsonrpc_ok(req_id, result)), Some(sid))
        }
        "ping" => (Some(jsonrpc_ok(req_id, json!({}))), None),
        "tools/list" => (
            Some(jsonrpc_ok(
                req_id,
                json!({ "tools": tool_definitions(include_gemini_tools) }),
            )),
            None,
        ),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return (
                    Some(jsonrpc_error(req_id, -32602, "Missing tool name")),
                    None,
                );
            };
            let args = params
                .get("arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let result = match call_tool(name, &args, include_gemini_tools).await {
                Ok(data) => {
                    let text =
                        serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string());
                    json!({
                        "content": [{ "type": "text", "text": text }],
                        "isError": false
                    })
                }
                Err(err) => json!({
                    "content": [{ "type": "text", "text": err }],
                    "isError": true
                }),
            };
            (Some(jsonrpc_ok(req_id, result)), None)
        }
        other => (
            Some(jsonrpc_error(
                req_id,
                -32601,
                format!("Method not found: {}", other),
            )),
            None,
        ),
    }
}

// ---------------------------------------------------------------- tool schemas

fn tool_definitions(include_gemini_tools: bool) -> Vec<Value> {
    let mut tools = vec![
        json!({
            "name": "list_songs",
            "description": "List songs in the Sing-Along Studio library (compact summaries with id, title, artist, audio_mode, hidot_count, review status). Optionally filter by a search query matching title or artist.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "search": { "type": "string", "description": "Optional case-insensitive filter on title or artist" }
                }
            }
        }),
        json!({
            "name": "get_song",
            "description": "Get full details for one song by song_id, including all attached hidot, audio metadata, and review status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "song_id": { "type": "string", "description": "Song ID (slug)" },
                    "include_verses": { "type": "boolean", "description": "Include full verses & word timings (default false to keep output compact)" }
                },
                "required": ["song_id"]
            }
        }),
        json!({
            "name": "list_hidot",
            "description": "List all hidot (audience riddles: question, answer, difficulty, images) attached to a specific song.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "song_id": { "type": "string", "description": "Song ID (slug)" }
                },
                "required": ["song_id"]
            }
        }),
        json!({
            "name": "add_hida",
            "description": "Append a new hida (riddle) to an existing song. Always appends; inspect list_hidot first to avoid duplicates. Accepts optional local file paths for PNG/JPEG question and answer images.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "song_id": { "type": "string", "description": "Target song ID" },
                    "question": { "type": "string", "description": "Question slide text (optional if question_image_path is provided)" },
                    "answer": { "type": "string", "description": "Answer slide text" },
                    "difficulty": { "type": "string", "enum": ["easy", "hard"], "description": "Difficulty level (default: easy)" },
                    "question_image_path": { "type": "string", "description": "Absolute local file path to a PNG or JPEG image for the question slide" },
                    "answer_image_path": { "type": "string", "description": "Absolute local file path to a PNG or JPEG image for the answer slide" },
                    "answer_image_mode": { "type": "string", "enum": ["reuse", "custom", "none"], "description": "How images display on the answer slide (default: 'custom' if answer_image_path is set, else 'reuse')" }
                },
                "required": ["song_id"]
            }
        }),
        json!({
            "name": "update_hida",
            "description": "Update an existing hida on a song. Only fields you pass are modified.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "song_id": { "type": "string", "description": "Target song ID" },
                    "hida_id": { "type": "string", "description": "Hida ID to update" },
                    "question": { "type": "string" },
                    "answer": { "type": "string" },
                    "difficulty": { "type": "string", "enum": ["easy", "hard"] },
                    "question_image_path": { "type": "string", "description": "Local PNG/JPEG path replacing the question image" },
                    "answer_image_path": { "type": "string", "description": "Local PNG/JPEG path replacing the answer image" },
                    "clear_question_image": { "type": "boolean" },
                    "clear_answer_image": { "type": "boolean" },
                    "answer_image_mode": { "type": "string", "enum": ["reuse", "custom", "none"] }
                },
                "required": ["song_id", "hida_id"]
            }
        }),
        json!({
            "name": "delete_hida",
            "description": "Remove a hida from a song and delete any orphaned hida image files.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "song_id": { "type": "string" },
                    "hida_id": { "type": "string" }
                },
                "required": ["song_id", "hida_id"]
            }
        }),
        json!({
            "name": "prepare_song",
            "description": "Start the autonomous AI song preparation flow for a single song. If karaoke_file_path or karaoke_url is given, the song starts in two_versions mode using that karaoke track, searches YouTube for the singer track, times lyrics, runs QA, generates an AI background, and saves to the library as needs_review. By default pin_karaoke is false so the agent stays free to swap karaoke, switch to vocal removal from YouTube singer, or cut vocals directly from the supplied audio if a singer version was sent by mistake or no good match exists. Poll progress with get_job_status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Song title" },
                    "artist": { "type": "string", "description": "Artist name" },
                    "audio_mode": { "type": "string", "enum": ["singer_only", "two_versions"], "description": "Audio mode (default: singer_only, automatically starts in two_versions when karaoke_file_path or karaoke_url is set)" },
                    "karaoke_file_path": { "type": "string", "description": "Absolute local path to a karaoke audio file (.mp3, .m4a, .wav, .ogg, .flac, .mp4)" },
                    "karaoke_url": { "type": "string", "description": "Optional YouTube URL for the karaoke track" },
                    "pin_karaoke": { "type": "boolean", "description": "If true, locks the supplied karaoke track so the agent cannot swap it or switch to vocal removal (default: false)" },
                    "singer_file_path": { "type": "string", "description": "Optional absolute local path to a singer audio file" },
                    "singer_url": { "type": "string", "description": "Optional YouTube URL for the singer track" },
                    "lyrics": { "type": "string", "description": "Optional lyrics override (omit by default so the app fetches fresh full lyrics from the web)" },
                    "guidance": { "type": "string", "description": "Optional instructions for the AI preparation agent" }
                },
                "required": ["title", "artist"]
            }
        }),
        json!({
            "name": "prepare_batch",
            "description": "Start a batch AI song preparation job for multiple songs at once (runs AI steps in parallel while serializing yt-dlp and vocal removal). Each item may supply a local karaoke_file_path (unpinned by default so the agent starts with it but stays free to swap karaoke or cut vocals from the supplied audio if needed). Poll with get_batch_status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "items": {
                        "type": "array",
                        "description": "Songs to prepare (1 to 100 items)",
                        "items": {
                            "type": "object",
                            "properties": {
                                "title": { "type": "string" },
                                "artist": { "type": "string" },
                                "audio_mode": { "type": "string", "enum": ["singer_only", "two_versions"] },
                                "karaoke_file_path": { "type": "string", "description": "Absolute local path to a karaoke audio file" },
                                "karaoke_url": { "type": "string" },
                                "pin_karaoke": { "type": "boolean", "description": "If true, locks the supplied karaoke track (default: false)" },
                                "singer_file_path": { "type": "string", "description": "Absolute local path to a singer audio file" },
                                "singer_url": { "type": "string" },
                                "lyrics": { "type": "string", "description": "Optional lyrics override (omit by default so the app fetches fresh lyrics)" },
                                "guidance": { "type": "string" },
                                "skip": { "type": "boolean" }
                            },
                            "required": ["title", "artist"]
                        }
                    }
                },
                "required": ["items"]
            }
        }),
        json!({
            "name": "get_job_status",
            "description": "Poll the status of a single-song AI preparation or retry job by job_id. Returns state (running/done/error/cancelled), stage, progress, detail, error, and song_id when available.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "job_id": { "type": "string" }
                },
                "required": ["job_id"]
            }
        }),
        json!({
            "name": "get_batch_status",
            "description": "Get live status for a batch AI preparation run (including every row's status, stage, song_id once saved, issues, and cost). Omit batch_id to list all active/recent batches.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "batch_id": { "type": "string", "description": "Optional batch ID; omit to list active/recent batches" }
                }
            }
        }),
        json!({
            "name": "retry_song",
            "description": "Re-run the AI preparation agent on an existing song with updated guidance or replacement audio files/URLs (karaoke is unpinned by default unless pin_karaoke=true).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "song_id": { "type": "string" },
                    "guidance": { "type": "string" },
                    "karaoke_file_path": { "type": "string" },
                    "karaoke_url": { "type": "string" },
                    "pin_karaoke": { "type": "boolean", "description": "If true, locks the karaoke track (default: false)" },
                    "singer_file_path": { "type": "string" },
                    "singer_url": { "type": "string" }
                },
                "required": ["song_id"]
            }
        }),
        json!({
            "name": "control_batch",
            "description": "Pause, resume, cancel a batch AI preparation job, or retry a single failed/cancelled row.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "batch_id": { "type": "string" },
                    "action": { "type": "string", "enum": ["pause", "resume", "cancel", "retry_row"] },
                    "row_id": { "type": "string", "description": "Required when action is 'retry_row'" }
                },
                "required": ["batch_id", "action"]
            }
        }),
        json!({
            "name": "list_performances",
            "description": "List all saved performances (setlists) in Sing-Along Studio.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "get_performance",
            "description": "Get full details of a saved performance (setlist) by performance_id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "performance_id": { "type": "string" }
                },
                "required": ["performance_id"]
            }
        }),
        json!({
            "name": "create_performance",
            "description": "Create a new saved performance (setlist) from an ordered list of song_ids or explicit items (with optional per-song hida_id overrides).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Performance title" },
                    "date": { "type": "string", "description": "Optional date string (e.g. YYYY-MM-DD)" },
                    "song_ids": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Ordered list of song IDs (used if items is omitted)"
                    },
                    "items": {
                        "type": "array",
                        "description": "Optional explicit performance items (e.g. {\"type\":\"song\",\"song_id\":\"...\",\"hida_id\":\"...\"})",
                        "items": { "type": "object" }
                    }
                },
                "required": ["title"]
            }
        }),
    ];
    tools.extend(crate::mcp_prep::prep_tool_definitions());
    if !include_gemini_tools {
        tools.retain(|t| {
            t.get("name")
                .and_then(Value::as_str)
                .is_none_or(|name| !is_gemini_api_tool(name))
        });
    }
    tools
}

// ---------------------------------------------------------------- tool helpers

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

fn read_local_file(path_str: &str, label: &str) -> Result<(Vec<u8>, String), String> {
    let path = Path::new(path_str);
    if !path.is_file() {
        return Err(format!("{} file not found: {}", label, path_str));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| format!("Failed to read {} file '{}': {}", label, path_str, e))?;
    if bytes.is_empty() {
        return Err(format!("{} file is empty: {}", label, path_str));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_else(|| ".mp3".into());
    Ok((bytes, ext))
}

fn song_summary(song: &Song) -> Value {
    json!({
        "id": song.id,
        "title": song.title(),
        "artist": song.artist(),
        "duration": song.duration,
        "audio_mode": song.audio_mode,
        "has_audio": song.has_audio.unwrap_or(false),
        "has_singer": song.has_singer.unwrap_or(false),
        "is_video": song.is_video(),
        "ai_review_status": song.ai_review_status,
        "hidot_count": song.hidot.len(),
        "bpm": song.bpm.value(),
        "youtube_url": song.youtube_url,
        "singer_youtube_url": song.singer_youtube_url,
    })
}

fn song_detail(song: &Song, include_verses: bool) -> Value {
    let mut val = json!({
        "id": song.id,
        "title": song.title(),
        "artist": song.artist(),
        "duration": song.duration,
        "audio_mode": song.audio_mode,
        "has_audio": song.has_audio.unwrap_or(false),
        "has_singer": song.has_singer.unwrap_or(false),
        "is_video": song.is_video(),
        "ai_review_status": song.ai_review_status,
        "ai_review_summary": song.ai_review_summary,
        "bpm": song.bpm.value(),
        "youtube_url": song.youtube_url,
        "singer_youtube_url": song.singer_youtube_url,
        "verses_count": song.verses.len(),
        "hidot": song.hidot,
    });
    if include_verses {
        if let Some(obj) = val.as_object_mut() {
            obj.insert(
                "verses".into(),
                serde_json::to_value(&song.verses).unwrap_or(Value::Null),
            );
        }
    }
    val
}

// ---------------------------------------------------------------- tool dispatch

async fn call_tool(
    name: &str,
    args: &Map<String, Value>,
    include_gemini_tools: bool,
) -> Result<Value, String> {
    if !include_gemini_tools && is_gemini_api_tool(name) {
        return Err(format!(
            "Tool '{}' is disabled because it invokes the app's paid Gemini API workflow. Set SINGALONG_MCP_GEMINI_TOOLS=1 in .env and restart Sing-Along Studio to enable it.",
            name
        ));
    }
    if let Some(res) = crate::mcp_prep::try_call_prep_tool(name, args).await {
        return res;
    }
    match name {
        "list_songs" => {
            let search = str_arg(args, "search");
            let songs = tokio::task::spawn_blocking(move || storage::list_songs(search.as_deref()))
                .await
                .map_err(|e| e.to_string())?;
            let summaries: Vec<Value> = songs.iter().map(song_summary).collect();
            Ok(json!({ "count": summaries.len(), "songs": summaries }))
        }
        "get_song" => {
            let song_id = req_str_arg(args, "song_id")?;
            let include_verses = bool_arg(args, "include_verses");
            let song = tokio::task::spawn_blocking(move || storage::get_song(&song_id))
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "Song not found".to_string())?;
            Ok(song_detail(&song, include_verses))
        }
        "list_hidot" => {
            let song_id = req_str_arg(args, "song_id")?;
            let song = tokio::task::spawn_blocking(move || storage::get_song(&song_id))
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "Song not found".to_string())?;
            Ok(json!({
                "song_id": song.id,
                "title": song.title(),
                "count": song.hidot.len(),
                "hidot": song.hidot,
            }))
        }
        "add_hida" => {
            let song_id = req_str_arg(args, "song_id")?;
            let q_img_path = str_arg(args, "question_image_path");
            let a_img_path = str_arg(args, "answer_image_path");
            let input = NewHidaInput {
                question: str_arg(args, "question"),
                answer: str_arg(args, "answer"),
                difficulty: str_arg(args, "difficulty"),
                question_image: match q_img_path.as_deref() {
                    Some(p) => Some(read_local_file(p, "question_image")?.0),
                    None => None,
                },
                answer_image: match a_img_path.as_deref() {
                    Some(p) => Some(read_local_file(p, "answer_image")?.0),
                    None => None,
                },
                answer_image_mode: str_arg(args, "answer_image_mode"),
            };
            let id_for_event = song_id.clone();
            let res = tokio::task::spawn_blocking(move || storage::add_hida(&song_id, input))
                .await
                .map_err(|e| e.to_string())??;
            let Some((hida, song)) = res else {
                return Err("Song not found".into());
            };
            live_events::publish(LiveEvent::SongsChanged {
                song_id: Some(id_for_event),
                reason: "hida_added".into(),
            });
            Ok(json!({
                "song_id": song.id,
                "hida": hida,
                "hidot_count": song.hidot.len(),
            }))
        }
        "update_hida" => {
            let song_id = req_str_arg(args, "song_id")?;
            let hida_id = req_str_arg(args, "hida_id")?;
            let q_img_path = str_arg(args, "question_image_path");
            let a_img_path = str_arg(args, "answer_image_path");
            let input = UpdateHidaInput {
                question: args
                    .get("question")
                    .and_then(Value::as_str)
                    .map(String::from),
                answer: args.get("answer").and_then(Value::as_str).map(String::from),
                difficulty: str_arg(args, "difficulty"),
                question_image: match q_img_path.as_deref() {
                    Some(p) => Some(read_local_file(p, "question_image")?.0),
                    None => None,
                },
                answer_image: match a_img_path.as_deref() {
                    Some(p) => Some(read_local_file(p, "answer_image")?.0),
                    None => None,
                },
                clear_question_image: bool_arg(args, "clear_question_image"),
                clear_answer_image: bool_arg(args, "clear_answer_image"),
                answer_image_mode: str_arg(args, "answer_image_mode"),
            };
            let id_for_event = song_id.clone();
            let res = tokio::task::spawn_blocking(move || {
                storage::update_hida(&song_id, &hida_id, input)
            })
            .await
            .map_err(|e| e.to_string())??;
            let Some((hida, song)) = res else {
                return Err("Song or hida not found".into());
            };
            live_events::publish(LiveEvent::SongsChanged {
                song_id: Some(id_for_event),
                reason: "hida_updated".into(),
            });
            Ok(json!({
                "song_id": song.id,
                "hida": hida,
                "hidot_count": song.hidot.len(),
            }))
        }
        "delete_hida" => {
            let song_id = req_str_arg(args, "song_id")?;
            let hida_id = req_str_arg(args, "hida_id")?;
            let id_for_event = song_id.clone();
            let res = tokio::task::spawn_blocking(move || storage::delete_hida(&song_id, &hida_id))
                .await
                .map_err(|e| e.to_string())??;
            let Some(song) = res else {
                return Err("Song or hida not found".into());
            };
            live_events::publish(LiveEvent::SongsChanged {
                song_id: Some(id_for_event),
                reason: "hida_deleted".into(),
            });
            Ok(json!({
                "deleted": true,
                "song_id": song.id,
                "hidot_count": song.hidot.len(),
            }))
        }
        "prepare_song" => {
            let title = req_str_arg(args, "title")?;
            let artist = req_str_arg(args, "artist")?;
            let audio_mode = str_arg(args, "audio_mode")
                .filter(|s| matches!(s.as_str(), "singer_only" | "two_versions"))
                .unwrap_or_else(|| "singer_only".into());
            let karaoke_file = match str_arg(args, "karaoke_file_path") {
                Some(p) => Some(read_local_file(&p, "karaoke")?),
                None => None,
            };
            let singer_file = match str_arg(args, "singer_file_path") {
                Some(p) => Some(read_local_file(&p, "singer")?),
                None => None,
            };
            let req = PrepareSongRequest {
                title: title.clone(),
                artist: artist.clone(),
                audio_mode,
                karaoke_file,
                karaoke_url: str_arg(args, "karaoke_url"),
                singer_file,
                singer_url: str_arg(args, "singer_url"),
                lyrics: str_arg(args, "lyrics"),
                guidance: str_arg(args, "guidance"),
                batch_id: None,
                pin_karaoke: Some(bool_arg(args, "pin_karaoke")),
            };
            let job_id = song_agent::start_prepare_song(req);
            live_events::publish(LiveEvent::JobStarted {
                job_id: job_id.clone(),
                title,
                artist,
            });
            Ok(json!({ "job_id": job_id }))
        }
        "prepare_batch" => {
            let raw_items = args
                .get("items")
                .and_then(Value::as_array)
                .ok_or_else(|| "Missing required array parameter 'items'".to_string())?;
            if raw_items.is_empty() {
                return Err("'items' must contain at least one song".into());
            }
            let mut items = Vec::with_capacity(raw_items.len());
            for (idx, item) in raw_items.iter().enumerate() {
                let obj = item
                    .as_object()
                    .ok_or_else(|| format!("items[{}] must be an object", idx))?;
                let title = req_str_arg(obj, "title")
                    .map_err(|_| format!("items[{}] is missing 'title'", idx))?;
                let artist = req_str_arg(obj, "artist")
                    .map_err(|_| format!("items[{}] is missing 'artist'", idx))?;
                let karaoke_file = match str_arg(obj, "karaoke_file_path") {
                    Some(p) => Some(read_local_file(&p, &format!("items[{}].karaoke", idx))?),
                    None => None,
                };
                let singer_file = match str_arg(obj, "singer_file_path") {
                    Some(p) => Some(read_local_file(&p, &format!("items[{}].singer", idx))?),
                    None => None,
                };
                items.push(BatchItemRequest {
                    title,
                    artist,
                    audio_mode: str_arg(obj, "audio_mode")
                        .filter(|s| matches!(s.as_str(), "singer_only" | "two_versions")),
                    karaoke_url: str_arg(obj, "karaoke_url"),
                    singer_url: str_arg(obj, "singer_url"),
                    karaoke_file,
                    singer_file,
                    lyrics: str_arg(obj, "lyrics"),
                    guidance: str_arg(obj, "guidance"),
                    skip: bool_arg(obj, "skip"),
                    pin_karaoke: Some(bool_arg(obj, "pin_karaoke")),
                });
            }
            let count = items.len();
            let batch = batch_prep::start_batch(items)?;
            let batch_id = batch
                .get("batch_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            live_events::publish(LiveEvent::BatchStarted {
                batch_id: batch_id.clone(),
                count,
            });
            Ok(json!({ "batch_id": batch_id, "batch": batch }))
        }
        "get_job_status" => {
            let job_id = req_str_arg(args, "job_id")?;
            let mut status =
                jobs::status(&job_id).ok_or_else(|| format!("Job '{}' not found", job_id))?;
            // Surface song_id from the finished job result payload when present (JSON results only)
            if status.get("state").and_then(Value::as_str) == Some("done") {
                if let Some((bytes, content_type)) = jobs::result_with_type(&job_id) {
                    if content_type.contains("json") {
                        if let Ok(parsed_result) = serde_json::from_slice::<Value>(&bytes) {
                            if let Some(obj) = status.as_object_mut() {
                                if let Some(sid) = parsed_result.get("song_id").cloned() {
                                    obj.insert("song_id".into(), sid);
                                }
                                obj.insert("result".into(), parsed_result);
                            }
                        }
                    }
                }
            }
            Ok(status)
        }
        "get_batch_status" => {
            if let Some(batch_id) = str_arg(args, "batch_id") {
                batch_prep::get_batch(&batch_id)
                    .ok_or_else(|| format!("Batch '{}' not found", batch_id))
            } else {
                Ok(json!({ "batches": batch_prep::list_active_batches() }))
            }
        }
        "retry_song" => {
            let song_id = req_str_arg(args, "song_id")?;
            let karaoke_file = match str_arg(args, "karaoke_file_path") {
                Some(p) => Some(read_local_file(&p, "karaoke")?),
                None => None,
            };
            let singer_file = match str_arg(args, "singer_file_path") {
                Some(p) => Some(read_local_file(&p, "singer")?),
                None => None,
            };
            let existing = storage::get_song(&song_id);
            let title = existing
                .as_ref()
                .map(|s| s.title().to_string())
                .unwrap_or_else(|| song_id.clone());
            let artist = existing
                .as_ref()
                .map(|s| s.artist().to_string())
                .unwrap_or_default();
            let job_id = song_agent::start_retry_song(RetrySongRequest {
                song_id,
                guidance: str_arg(args, "guidance"),
                karaoke_file,
                karaoke_url: str_arg(args, "karaoke_url"),
                singer_file,
                singer_url: str_arg(args, "singer_url"),
                pin_karaoke: Some(bool_arg(args, "pin_karaoke")),
            })?;
            live_events::publish(LiveEvent::JobStarted {
                job_id: job_id.clone(),
                title,
                artist,
            });
            Ok(json!({ "job_id": job_id }))
        }
        "control_batch" => {
            let batch_id = req_str_arg(args, "batch_id")?;
            let action = req_str_arg(args, "action")?;
            match action.as_str() {
                "pause" => batch_prep::pause_batch(&batch_id),
                "resume" => batch_prep::resume_batch(&batch_id),
                "cancel" => batch_prep::cancel_batch(&batch_id),
                "retry_row" => {
                    let row_id = req_str_arg(args, "row_id")?;
                    batch_prep::retry_row(&batch_id, &row_id)
                }
                other => Err(format!(
                    "Invalid batch action '{}': expected pause, resume, cancel, or retry_row",
                    other
                )),
            }
        }
        "list_performances" => {
            let perfs = tokio::task::spawn_blocking(storage::list_performances)
                .await
                .map_err(|e| e.to_string())?;
            let summaries: Vec<Value> = perfs
                .iter()
                .map(|p| {
                    let song_ids = p.get("song_ids").cloned().unwrap_or_else(|| json!([]));
                    let song_count = song_ids.as_array().map(Vec::len).unwrap_or(0);
                    json!({
                        "id": p.get("id").cloned().unwrap_or(Value::Null),
                        "title": p.get("title").cloned().unwrap_or(Value::Null),
                        "date": p.get("date").cloned().unwrap_or(Value::Null),
                        "song_count": song_count,
                        "song_ids": song_ids,
                    })
                })
                .collect();
            Ok(json!({ "count": summaries.len(), "performances": summaries }))
        }
        "get_performance" => {
            let perf_id = req_str_arg(args, "performance_id")?;
            let perf = tokio::task::spawn_blocking(move || storage::get_performance(&perf_id))
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "Performance not found".to_string())?;
            Ok(Value::Object(perf))
        }
        "create_performance" => {
            let title = req_str_arg(args, "title")?;
            let mut perf = Map::new();
            perf.insert("title".into(), json!(title));
            if let Some(date) = str_arg(args, "date") {
                perf.insert("date".into(), json!(date));
            }
            if let Some(items) = args.get("items").and_then(Value::as_array) {
                perf.insert("items".into(), Value::Array(items.clone()));
            } else if let Some(song_ids) = args.get("song_ids").and_then(Value::as_array) {
                let ids: Vec<String> = song_ids
                    .iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect();
                let items: Vec<Value> = ids
                    .iter()
                    .map(|id| json!({ "type": "song", "song_id": id }))
                    .collect();
                perf.insert("song_ids".into(), json!(ids));
                perf.insert("items".into(), Value::Array(items));
            } else {
                perf.insert("song_ids".into(), json!([]));
                perf.insert("items".into(), json!([]));
            }
            let saved = tokio::task::spawn_blocking(move || storage::save_performance(perf))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            let perf_id = saved.get("id").and_then(Value::as_str).map(String::from);
            live_events::publish(LiveEvent::PerformancesChanged {
                performance_id: perf_id,
                reason: "performance_created".into(),
            });
            Ok(Value::Object(saved))
        }
        other => Err(format!("Unknown tool: {}", other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_check_allows_only_localhost() {
        assert!(is_allowed_origin("http://localhost"));
        assert!(is_allowed_origin("http://localhost:8765"));
        assert!(is_allowed_origin("http://127.0.0.1:8000"));
        assert!(is_allowed_origin("http://[::1]:8765"));
        assert!(is_allowed_origin("https://127.0.0.1"));
        assert!(!is_allowed_origin("https://evil.example.com"));
        assert!(!is_allowed_origin("http://localhost.evil.com"));
        assert!(!is_allowed_origin("http://127.0.0.1.evil.com:8765"));
        assert!(!is_allowed_origin("null"));
    }

    #[tokio::test]
    async fn mcp_handshake_and_tools_list() {
        let (init_resp, sid) = dispatch_message_with_config(
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "test-client", "version": "1.0" }
                }
            }),
            false,
        )
        .await;
        assert!(sid.is_some());
        let init = init_resp.unwrap();
        assert_eq!(init["id"], 1);
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], SERVER_NAME);
        let instructions = init["result"]["instructions"].as_str().unwrap();
        assert!(!instructions.contains("prepare_song"));

        // Notification yields no response body
        let (notif_resp, _) = dispatch_message_with_config(
            json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            }),
            false,
        )
        .await;
        assert!(notif_resp.is_none());

        // By default, tools/list omits paid Gemini-backed tools and exposes the 11 non-Gemini tools
        let (list_resp, _) = dispatch_message_with_config(
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list",
                "params": {}
            }),
            false,
        )
        .await;
        let tools = list_resp.unwrap()["result"]["tools"]
            .as_array()
            .unwrap()
            .clone();
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect();
        for expected in [
            "list_songs",
            "get_song",
            "get_song_assets",
            "list_hidot",
            "add_hida",
            "update_hida",
            "delete_hida",
            "get_job_status",
            "get_batch_status",
            "list_performances",
            "get_performance",
            "create_performance",
            "fetch_web_page",
            "search_youtube",
            "download_youtube_audio",
            "trim_audio",
            "time_song",
            "inspect_verse_timing",
            "exclude_scribe_ranges",
            "choose_timing_source",
            "remove_vocals",
            "save_song",
            "colab_batch_gpu",
        ] {
            assert!(names.contains(&expected), "missing tool {}", expected);
        }
        assert_eq!(names.len(), 23);
        for hidden in GEMINI_API_TOOLS {
            assert!(
                !names.contains(hidden),
                "Gemini tool {} should be hidden by default",
                hidden
            );
            // Direct tools/call is also rejected when disabled
            let (call_resp, _) = dispatch_message_with_config(
                json!({
                    "jsonrpc": "2.0",
                    "id": 99,
                    "method": "tools/call",
                    "params": { "name": hidden, "arguments": {} }
                }),
                false,
            )
            .await;
            let res = call_resp.unwrap();
            assert_eq!(res["result"]["isError"], true);
            assert!(res["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("SINGALONG_MCP_GEMINI_TOOLS=1"));
        }

        // When explicitly enabled, tools/list exposes all 26 tools
        let (enabled_resp, _) = dispatch_message_with_config(
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/list",
                "params": {}
            }),
            true,
        )
        .await;
        let enabled_json = enabled_resp.unwrap();
        let enabled_names: Vec<&str> = enabled_json["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect();
        for gemini_tool in GEMINI_API_TOOLS {
            assert!(
                enabled_names.contains(gemini_tool),
                "expected {} when SINGALONG_MCP_GEMINI_TOOLS=1",
                gemini_tool
            );
        }
        assert_eq!(enabled_names.len(), 27);
    }

    #[tokio::test]
    async fn http_endpoint_handles_origin_methods_and_jsonrpc() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router()).await;
        });

        let client = reqwest::Client::new();
        let url = format!("http://{}/mcp", addr);

        let post_json = |body: Value| {
            client
                .post(&url)
                .header(header::CONTENT_TYPE, "application/json")
                .body(serde_json::to_vec(&body).unwrap())
        };

        // Non-localhost Origin is rejected with 403
        let bad_origin = post_json(json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
            .header("Origin", "https://evil.example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(bad_origin.status(), reqwest::StatusCode::FORBIDDEN);

        // GET returns 405 Method Not Allowed
        let get_resp = client.get(&url).send().await.unwrap();
        assert_eq!(get_resp.status(), reqwest::StatusCode::METHOD_NOT_ALLOWED);

        // POST initialize succeeds with Mcp-Session-Id header
        let init_resp = post_json(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "0.1" }
            }
        }))
        .send()
        .await
        .unwrap();
        assert_eq!(init_resp.status(), reqwest::StatusCode::OK);
        assert!(init_resp.headers().contains_key("mcp-session-id"));
        let init_bytes = init_resp.bytes().await.unwrap();
        let init_json: Value = serde_json::from_slice(&init_bytes).unwrap();
        assert_eq!(init_json["result"]["serverInfo"]["name"], SERVER_NAME);

        // Notification returns 202 Accepted
        let notif_resp = post_json(json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .send()
        .await
        .unwrap();
        assert_eq!(notif_resp.status(), reqwest::StatusCode::ACCEPTED);

        // Unknown tool returns isError=true inside valid JSON-RPC result
        let err_resp = post_json(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "no_such_tool", "arguments": {} }
        }))
        .send()
        .await
        .unwrap();
        assert_eq!(err_resp.status(), reqwest::StatusCode::OK);
        let err_bytes = err_resp.bytes().await.unwrap();
        let err_json: Value = serde_json::from_slice(&err_bytes).unwrap();
        assert_eq!(err_json["result"]["isError"], true);

        // DELETE closes session cleanly
        let del_resp = client.delete(&url).send().await.unwrap();
        assert_eq!(del_resp.status(), reqwest::StatusCode::OK);

        server.abort();
    }
}
