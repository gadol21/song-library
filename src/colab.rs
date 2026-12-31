//! Google Colab GPU runtime manager and pipelined inference client for batch preparation.
//!
//! Used automatically during in-app batch preparation (`batch_prep`) and Antigravity MCP batches
//! whenever Google Colab is connected in Settings and a GPU runtime is available. If Colab is
//! disconnected, rate-limited, out of quota, or drops mid-job, callers fall back seamlessly to
//! local ONNX Runtime execution.
//!
//! Lifecycle guarantees (zero wasted Compute Units):
//! - Batch leases are lazy: acquiring a lease (`batch_prep` or `colab_batch_gpu("start")`) does
//!   NOT boot a GPU VM until the first actual `remove_vocals` or 1K->2K upscale job runs, so zero
//!   quota is spent during lyrics search, YouTube downloads, timing, or audio QA.
//! - As soon as all leases are released and the last in-flight GPU job finishes, `DeleteRuntime`
//!   is called immediately.
//! - If a warm GPU VM sits idle with zero in-flight jobs for 5 minutes (e.g., during a long Stage
//!   1-3 gap between waves), the VM is torn down automatically while keeping the batch lease armed
//!   so subsequent songs seamlessly re-provision a GPU on demand.
//! - Manual MCP leases also have a 45-minute inactivity safety cap, and app shutdown synchronously
//!   deletes any active runtime before exit.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::{json, Value};
use tokio::sync::{Notify, RwLock, Semaphore};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

use crate::colab_auth;
use crate::log;
use crate::upscale::{TARGET_2K_HEIGHT, TARGET_2K_WIDTH};
use crate::vocal_queue::VocalRemovalOutcome;

const DEFAULT_COLAB_API: &str = "https://colaboratory.googleapis.com";

/// Maximum audio file size uploaded in a single Jupyter `/api/contents` PUT (API limit is 50 MB).
const MAX_UPLOAD_BYTES: usize = 45 * 1024 * 1024;

/// Pipelined vocal jobs kept in flight simultaneously against one Colab GPU runtime so upload,
/// `ffmpeg` decode, GPU inference, MP3 encode, and download overlap smoothly.
const MAX_COLAB_VOCAL_CONCURRENCY: usize = 3;

/// Concurrent 1K -> 2K background upscales allowed in flight on the Colab GPU runtime.
const MAX_COLAB_UPSCALE_CONCURRENCY: usize = 4;

/// After a `CreateRuntime` failure (e.g. quota exhausted / no GPU capacity), skip retrying Colab
/// briefly so every song in the batch falls back immediately to local ONNX instead of waiting.
const FAILURE_COOLDOWN: Duration = Duration::from_secs(90);

/// Tear down an idle Colab GPU VM after 5 minutes with zero in-flight jobs while preserving active
/// batch leases, so multi-wave batches never pay for idle GPU time and seamlessly re-provision on
/// the next wave's first GPU job.
const IDLE_RUNTIME_TIMEOUT: Duration = Duration::from_secs(300);

/// Hard inactivity failsafe for forgotten manual MCP batch leases (`colab_batch_gpu("start")`) in
/// case an external agent crashes or disconnects without calling `stop`.
const MCP_LEASE_MAX_LIFETIME: Duration = Duration::from_secs(45 * 60);

/// Brief grace window for auto-detected MCP batches (when multiple jobs arrive concurrently without
/// an explicit `colab_batch_gpu("start")` call) so back-to-back `remove_vocals` -> `save_song`
/// upscale calls reuse the same warm runtime before immediate teardown.
const AUTO_BATCH_GRACE: Duration = Duration::from_secs(20);

/// Pinned model assets matching `src/vocals.rs` and `src/upscale.rs`.
const VOCAL_MODEL_URL: &str = "https://github.com/TRvlvr/model_repo/releases/download/all_public_uvr_models/UVR-MDX-NET-Inst_HQ_4.onnx";
const VOCAL_MODEL_SHA256: &str =
    "3c4b5b9b05090fdf238f38ba5046813982d50e2a652e9cb3324ea79720c3c9c8";
const UPSCALE_MODEL_URL: &str = "https://huggingface.co/CoderViking/realesr-general-x4v3-onnx/resolve/c6a971706797c7502945a2b4c4274fce4900d4ab/realesr-general-x4v3.onnx";
const UPSCALE_MODEL_SHA256: &str =
    "1940a93ee08283a0a7286183186357b1688fe9fa8ede74604b424586aaddf112";

fn api_base() -> String {
    std::env::var("COLAB_API_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .unwrap_or_else(|| DEFAULT_COLAB_API.to_string())
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn url_encode(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

fn http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .expect("reqwest client")
    })
}

// --------------------------------------------------------------------------- Colab REST API

#[derive(Debug, Clone)]
struct RuntimeSpecKey {
    variant: String,
    accelerator: String,
    shape: String,
}

impl RuntimeSpecKey {
    fn to_json(&self) -> Value {
        json!({
            "variant": self.variant,
            "accelerator": self.accelerator,
            "shape": self.shape,
        })
    }
}

#[derive(Debug, Clone)]
struct ConnectionInfo {
    url: String,
    token: String,
    expire_epoch: u64,
}

fn parse_connection_info(runtime: &Value) -> Result<ConnectionInfo, String> {
    let conn = runtime
        .get("connectionInfo")
        .and_then(Value::as_object)
        .ok_or("Colab runtime missing connectionInfo")?;
    let url = conn
        .get("url")
        .and_then(Value::as_str)
        .ok_or("Colab connectionInfo missing url")?
        .trim_end_matches('/')
        .to_string();
    let token = conn
        .get("token")
        .and_then(Value::as_str)
        .ok_or("Colab connectionInfo missing token")?
        .to_string();
    let expire_epoch = conn
        .get("expireTime")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp().max(0) as u64)
        .unwrap_or_else(|| now_epoch_secs() + 3000);
    Ok(ConnectionInfo {
        url,
        token,
        expire_epoch,
    })
}

/// Probe the signed-in Google account's Colab subscription tier and eligible GPU accelerators.
pub async fn probe_account(
    access_token: &str,
    project_id: &str,
) -> Result<(Option<String>, Vec<String>), String> {
    let base = api_base();
    let sub_resp = http_client()
        .get(format!("{}/v1beta/subscription", base))
        .bearer_auth(access_token)
        .header("x-goog-user-project", project_id)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("Colab getSubscription failed: {}", e))?;
    let tier = if sub_resp.status().is_success() {
        sub_resp
            .text()
            .await
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.get("tier").and_then(Value::as_str).map(String::from))
    } else {
        None
    };

    let specs = list_runtime_specs(access_token, project_id).await?;
    let mut gpus: Vec<String> = Vec::new();
    for (spec, eligible) in &specs {
        if *eligible && spec.variant == "VARIANT_GPU" && !gpus.contains(&spec.accelerator) {
            gpus.push(spec.accelerator.clone());
        }
    }
    Ok((tier, gpus))
}

async fn list_runtime_specs(
    access_token: &str,
    project_id: &str,
) -> Result<Vec<(RuntimeSpecKey, bool)>, String> {
    let resp = http_client()
        .get(format!("{}/v1beta/runtimespecs", api_base()))
        .bearer_auth(access_token)
        .header("x-goog-user-project", project_id)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("Colab listRuntimeSpecs failed: {}", e))?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!(
            "Colab listRuntimeSpecs HTTP {}: {}",
            status.as_u16(),
            body
        ));
    }
    let v: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    if let Some(arr) = v.get("runtimeSpecs").and_then(Value::as_array) {
        for item in arr {
            let eligible = item
                .get("eligible")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let Some(key) = item.get("key").and_then(Value::as_object) else {
                continue;
            };
            let variant = key
                .get("variant")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let accelerator = key
                .get("accelerator")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let shape = key
                .get("shape")
                .and_then(Value::as_str)
                .unwrap_or("SHAPE_STANDARD")
                .to_string();
            out.push((
                RuntimeSpecKey {
                    variant,
                    accelerator,
                    shape,
                },
                eligible,
            ));
        }
    }
    Ok(out)
}

/// Choose candidate GPU specs in preference order for our lightweight ONNX models:
/// `L4 (standard)` -> `T4 (standard)` -> any other eligible `L4`/`T4` shape -> any eligible GPU.
fn preferred_gpu_specs(specs: &[(RuntimeSpecKey, bool)]) -> Vec<RuntimeSpecKey> {
    let eligible: Vec<&RuntimeSpecKey> = specs
        .iter()
        .filter(|(k, ok)| *ok && k.variant == "VARIANT_GPU")
        .map(|(k, _)| k)
        .collect();
    let mut ranked: Vec<RuntimeSpecKey> = Vec::new();
    let priorities = [
        ("L4", Some("SHAPE_STANDARD")),
        ("T4", Some("SHAPE_STANDARD")),
        ("L4", None),
        ("T4", None),
    ];
    for (acc, shape) in priorities {
        for k in &eligible {
            let shape_ok = shape.map_or(true, |s| k.shape == s);
            if k.accelerator.eq_ignore_ascii_case(acc)
                && shape_ok
                && !ranked
                    .iter()
                    .any(|r| r.accelerator == k.accelerator && r.shape == k.shape)
            {
                ranked.push((*k).clone());
            }
        }
    }
    for k in eligible {
        if !ranked
            .iter()
            .any(|r| r.accelerator == k.accelerator && r.shape == k.shape)
        {
            ranked.push(k.clone());
        }
    }
    ranked
}

async fn create_runtime_api(
    access_token: &str,
    project_id: &str,
    spec: &RuntimeSpecKey,
) -> Result<(String, ConnectionInfo), String> {
    let base = api_base();
    let req_id = crate::telemetry::new_attempt_id();
    let resp = http_client()
        .post(format!("{}/v1beta/runtimes?requestId={}", base, req_id))
        .bearer_auth(access_token)
        .header("x-goog-user-project", project_id)
        .header("Content-Type", "application/json")
        .body(json!({ "runtimeSpec": spec.to_json() }).to_string())
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|e| format!("Colab createRuntime network error: {}", e))?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!(
            "Colab createRuntime ({}) HTTP {}: {}",
            spec.accelerator,
            status.as_u16(),
            body
        ));
    }
    let mut op: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let op_name = op
        .get("name")
        .and_then(Value::as_str)
        .ok_or("Colab createRuntime missing operation name")?
        .to_string();

    let deadline = Instant::now() + Duration::from_secs(120);
    while !op.get("done").and_then(Value::as_bool).unwrap_or(false) {
        if Instant::now() >= deadline {
            return Err("Timed out waiting for Colab runtime creation".into());
        }
        let wait_s = deadline
            .saturating_duration_since(Instant::now())
            .as_secs()
            .clamp(5, 30);
        let w = http_client()
            .get(format!("{}/v1beta/{}:wait?timeout={}s", base, op_name, wait_s))
            .bearer_auth(access_token)
            .header("x-goog-user-project", project_id)
            .timeout(Duration::from_secs(wait_s + 15))
            .send()
            .await
            .map_err(|e| format!("Colab operations.wait failed: {}", e))?;
        let w = if w.status().as_u16() == 404 || w.status().as_u16() == 501 {
            tokio::time::sleep(Duration::from_secs(2)).await;
            http_client()
                .get(format!("{}/v1beta/{}", base, op_name))
                .bearer_auth(access_token)
                .header("x-goog-user-project", project_id)
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .map_err(|e| format!("Colab operations.get failed: {}", e))?
        } else {
            w
        };
        let ws = w.status();
        let wbody = w.text().await.unwrap_or_default();
        if !ws.is_success() {
            return Err(format!("Colab operation wait HTTP {}: {}", ws.as_u16(), wbody));
        }
        op = serde_json::from_str(&wbody).map_err(|e| e.to_string())?;
    }

    if let Some(err) = op.get("error") {
        return Err(format!("Colab runtime creation failed: {}", err));
    }

    let mut runtime = op.get("response").cloned().unwrap_or(Value::Null);
    let name = runtime
        .get("name")
        .and_then(Value::as_str)
        .ok_or("Colab createRuntime response missing runtime name")?
        .to_string();
    if runtime.get("connectionInfo").is_none() {
        runtime = get_runtime_api(access_token, project_id, &name).await?;
    }
    let conn = parse_connection_info(&runtime)?;
    Ok((name, conn))
}

async fn get_runtime_api(
    access_token: &str,
    project_id: &str,
    runtime_name: &str,
) -> Result<Value, String> {
    let resp = http_client()
        .get(format!("{}/v1beta/{}", api_base(), runtime_name))
        .bearer_auth(access_token)
        .header("x-goog-user-project", project_id)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("Colab getRuntime failed: {}", e))?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!(
            "Colab getRuntime HTTP {}: {}",
            status.as_u16(),
            body
        ));
    }
    serde_json::from_str(&body).map_err(|e| e.to_string())
}

async fn delete_runtime_api(
    access_token: &str,
    project_id: &str,
    runtime_name: &str,
) -> Result<(), String> {
    let resp = http_client()
        .delete(format!("{}/v1beta/{}", api_base(), runtime_name))
        .bearer_auth(access_token)
        .header("x-goog-user-project", project_id)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("Colab deleteRuntime failed: {}", e))?;
    let status = resp.status();
    if status.is_success() || status.as_u16() == 404 {
        return Ok(());
    }
    let body = resp.text().await.unwrap_or_default();
    Err(format!(
        "Colab deleteRuntime HTTP {}: {}",
        status.as_u16(),
        body
    ))
}

// --------------------------------------------------------------------------- Jupyter WebSocket Proxy

type WsSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct JupyterKernel {
    session_id: String,
    ws: WsSocket,
}

impl JupyterKernel {
    async fn connect(conn: &ConnectionInfo) -> Result<Self, String> {
        let sess_resp = http_client()
            .post(format!("{}/api/sessions", conn.url))
            .header("X-Colab-Runtime-Proxy-Token", &conn.token)
            .header("Content-Type", "application/json")
            .body(
                json!({
                    "path": "singalong_worker.ipynb",
                    "name": "singalong_worker.ipynb",
                    "type": "notebook",
                    "kernel": { "name": "python3" },
                })
                .to_string(),
            )
            .timeout(Duration::from_secs(45))
            .send()
            .await
            .map_err(|e| format!("Jupyter create session failed: {}", e))?;
        let status = sess_resp.status();
        let body = sess_resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!(
                "Jupyter create session HTTP {}: {}",
                status.as_u16(),
                body
            ));
        }
        let v: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
        let kernel_id = v
            .get("kernel")
            .and_then(|k| k.get("id"))
            .and_then(Value::as_str)
            .ok_or("Jupyter session response missing kernel.id")?
            .to_string();

        let session_id = crate::telemetry::new_attempt_id();
        let ws_base = if let Some(rest) = conn.url.strip_prefix("https://") {
            format!("wss://{}", rest)
        } else if let Some(rest) = conn.url.strip_prefix("http://") {
            format!("ws://{}", rest)
        } else {
            conn.url.clone()
        };
        let ws_url = format!(
            "{}/api/kernels/{}/channels?session_id={}&colab-runtime-proxy-token={}",
            ws_base,
            kernel_id,
            url_encode(&session_id),
            url_encode(&conn.token),
        );

        let mut req = ws_url
            .into_client_request()
            .map_err(|e| format!("Invalid Jupyter WS URL: {}", e))?;
        req.headers_mut().insert(
            "X-Colab-Runtime-Proxy-Token",
            HeaderValue::from_str(&conn.token).map_err(|e| e.to_string())?,
        );

        let (ws, _) = tokio::time::timeout(
            Duration::from_secs(30),
            tokio_tungstenite::connect_async(req),
        )
        .await
        .map_err(|_| "Timed out connecting to Colab Jupyter WebSocket".to_string())?
        .map_err(|e| format!("Jupyter WebSocket connect failed: {}", e))?;

        let mut kernel = Self { session_id, ws };
        kernel.handshake().await?;
        Ok(kernel)
    }

    fn make_msg(&self, msg_type: &str, content: Value) -> (String, String) {
        let msg_id = crate::telemetry::new_attempt_id();
        let payload = json!({
            "header": {
                "msg_id": msg_id,
                "username": "singalong",
                "session": self.session_id,
                "date": Utc::now().to_rfc3339(),
                "msg_type": msg_type,
                "version": "5.3",
            },
            "parent_header": {},
            "metadata": {},
            "content": content,
            "buffers": [],
            "channel": "shell",
        })
        .to_string();
        (msg_id, payload)
    }

    async fn recv_json(&mut self, timeout: Duration) -> Result<Value, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err("Timed out waiting for Colab Jupyter kernel frame".into());
            }
            let next = tokio::time::timeout(rem, self.ws.next())
                .await
                .map_err(|_| "Timed out waiting for Colab Jupyter kernel frame".to_string())?;
            match next {
                Some(Ok(Message::Text(txt))) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                        return Ok(v);
                    }
                }
                Some(Ok(Message::Binary(bin))) => {
                    if let Ok(v) = serde_json::from_slice::<Value>(&bin) {
                        return Ok(v);
                    }
                }
                Some(Ok(Message::Ping(p))) => {
                    let _ = self.ws.send(Message::Pong(p)).await;
                }
                Some(Ok(Message::Pong(_))) => {}
                Some(Ok(Message::Close(_))) | None => {
                    return Err("Colab Jupyter WebSocket closed unexpectedly".into());
                }
                Some(Err(e)) => {
                    return Err(format!("Colab Jupyter WebSocket error: {}", e));
                }
                _ => {}
            }
        }
    }

    async fn handshake(&mut self) -> Result<(), String> {
        let (msg_id, payload) = self.make_msg("kernel_info_request", json!({}));
        self.ws
            .send(Message::text(payload))
            .await
            .map_err(|e| format!("Failed sending kernel_info_request: {}", e))?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            let frame = self.recv_json(rem).await?;
            let parent = frame
                .get("parent_header")
                .and_then(|p| p.get("msg_id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let mtype = frame
                .get("msg_type")
                .or_else(|| frame.get("header").and_then(|h| h.get("msg_type")))
                .and_then(Value::as_str)
                .unwrap_or("");
            if parent == msg_id && mtype == "kernel_info_reply" {
                return Ok(());
            }
        }
    }

    async fn execute(&mut self, code: &str, timeout: Duration) -> Result<String, String> {
        let (msg_id, payload) = self.make_msg(
            "execute_request",
            json!({
                "code": code,
                "silent": false,
                "store_history": false,
                "user_expressions": {},
                "allow_stdin": false,
                "stop_on_error": true,
            }),
        );
        self.ws
            .send(Message::text(payload))
            .await
            .map_err(|e| format!("Failed sending execute_request: {}", e))?;

        let deadline = Instant::now() + timeout;
        let mut stdout = String::new();
        let mut reply_done = false;
        let mut idle_seen = false;
        while !(reply_done && idle_seen) {
            let rem = deadline.saturating_duration_since(Instant::now());
            let frame = self.recv_json(rem).await?;
            let parent = frame
                .get("parent_header")
                .and_then(|p| p.get("msg_id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if parent != msg_id {
                continue;
            }
            let mtype = frame
                .get("msg_type")
                .or_else(|| frame.get("header").and_then(|h| h.get("msg_type")))
                .and_then(Value::as_str)
                .unwrap_or("");
            let content = frame.get("content").cloned().unwrap_or(Value::Null);
            match mtype {
                "stream" => {
                    if let Some(t) = content.get("text").and_then(Value::as_str) {
                        stdout.push_str(t);
                    }
                }
                "error" => {
                    let ename = content
                        .get("ename")
                        .and_then(Value::as_str)
                        .unwrap_or("Error");
                    let evalue = content.get("evalue").and_then(Value::as_str).unwrap_or("");
                    return Err(format!("Colab kernel error: {}: {}", ename, evalue));
                }
                "execute_reply" => {
                    reply_done = true;
                    if content.get("status").and_then(Value::as_str) != Some("ok") {
                        let ename = content
                            .get("ename")
                            .and_then(Value::as_str)
                            .unwrap_or("Error");
                        let evalue = content.get("evalue").and_then(Value::as_str).unwrap_or("");
                        return Err(format!("Colab execute failed: {}: {}", ename, evalue));
                    }
                }
                "status"
                    if content.get("execution_state").and_then(Value::as_str) == Some("idle") =>
                {
                    idle_seen = true;
                }
                _ => {}
            }
        }
        Ok(stdout)
    }

    async fn close(&mut self) {
        let _ = self.ws.close(None).await;
    }
}

// --------------------------------------------------------------------------- Embedded Python Worker

/// One-time bootstrap script executed on a fresh Colab GPU runtime (~8-12s).
/// Installs `onnxruntime-gpu` via preinstalled `uv`, downloads & SHA-256 verifies both pinned
/// Sing-Along Studio ONNX models in parallel, loads them once onto CUDA, and exposes an async
/// thread-pooled job dispatcher (`submit_vocal_job`, `submit_upscale_job`, `cancel_job`,
/// `cleanup_job`) so `ffmpeg` decode/encode overlaps completely with CUDA inference.
fn bootstrap_python() -> String {
    format!(
        r#"
import hashlib, json, math, os, shutil, subprocess, threading, time, urllib.request
from concurrent.futures import ThreadPoolExecutor

os.makedirs("/content/models", exist_ok=True)
os.makedirs("/content/jobs", exist_ok=True)

if shutil.which("uv"):
    subprocess.check_call(["uv", "pip", "install", "--system", "-q", "onnxruntime-gpu"])
else:
    subprocess.check_call(["pip", "install", "-q", "onnxruntime-gpu"])

_MODELS = [
    ("vocal", {vocal_url:?}, "/content/models/UVR-MDX-NET-Inst_HQ_4.onnx", {vocal_sha:?}),
    ("upscale", {upscale_url:?}, "/content/models/realesr-general-x4v3.onnx", {upscale_sha:?}),
]

def _dl_verify(item):
    label, url, dst, want_sha = item
    if not os.path.isfile(dst):
        urllib.request.urlretrieve(url, dst)
    h = hashlib.sha256()
    with open(dst, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    if h.hexdigest() != want_sha:
        os.remove(dst)
        raise RuntimeError(f"{{label}} SHA-256 mismatch")

with ThreadPoolExecutor(max_workers=2) as _ex:
    list(_ex.map(_dl_verify, _MODELS))

import numpy as np
import torch
import onnxruntime as ort
from PIL import Image

if hasattr(ort, "preload_dlls"):
    try:
        ort.preload_dlls()
    except Exception:
        pass

_PROVIDERS = ["CUDAExecutionProvider", "CPUExecutionProvider"]
_VOCAL_SESS = ort.InferenceSession("/content/models/UVR-MDX-NET-Inst_HQ_4.onnx", providers=_PROVIDERS)
_UPSCALE_SESS = ort.InferenceSession("/content/models/realesr-general-x4v3.onnx", providers=_PROVIDERS)
if "CUDAExecutionProvider" not in _VOCAL_SESS.get_providers():
    raise RuntimeError("CUDAExecutionProvider unavailable for vocal model")

_GPU_LOCK = threading.Lock()
_CANCELLED = set()
_CANCEL_LOCK = threading.Lock()
_POOL = ThreadPoolExecutor(max_workers=6)

_N_FFT = 5120
_HOP = 1024
_DIM_F = 2560
_DIM_T = 256
_TRIM = _N_FFT // 2
_CHUNK_SIZE = _HOP * (_DIM_T - 1)
_GEN_SIZE = _CHUNK_SIZE - 2 * _TRIM
_FADE = _GEN_SIZE // 10
_ZERO_LOW_BINS = 3
_SR = 44100
_BATCH_CHUNKS = 4
_WINDOW = torch.hann_window(_N_FFT, device="cuda")

def _write_status(job_id, payload):
    d = f"/content/jobs/{{job_id}}"
    os.makedirs(d, exist_ok=True)
    tmp = f"{{d}}/status.json.tmp"
    dst = f"{{d}}/status.json"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(payload, f)
    os.replace(tmp, dst)

def _is_cancelled(job_id):
    with _CANCEL_LOCK:
        return job_id in _CANCELLED

def cancel_job(job_id):
    with _CANCEL_LOCK:
        _CANCELLED.add(job_id)

def cleanup_job(job_id):
    with _CANCEL_LOCK:
        _CANCELLED.discard(job_id)
    shutil.rmtree(f"/content/jobs/{{job_id}}", ignore_errors=True)

def _run_vocal_batch(inp_name, batch_np):
    try:
        return _VOCAL_SESS.run(None, {{inp_name: batch_np}})[0]
    except Exception:
        if batch_np.shape[0] == 1:
            raise
        outs = [_VOCAL_SESS.run(None, {{inp_name: batch_np[i:i+1]}})[0][0] for i in range(batch_np.shape[0])]
        return np.stack(outs, axis=0)

def _vocal_worker(job_id):
    try:
        if _is_cancelled(job_id):
            _write_status(job_id, {{"state": "cancelled"}})
            return
        in_path = f"/content/jobs/{{job_id}}/in.audio"
        out_path = f"/content/jobs/{{job_id}}/out.mp3"
        _write_status(job_id, {{"state": "running", "stage": "decode", "done": 0, "total": 0}})
        raw = subprocess.check_output([
            "ffmpeg", "-v", "error", "-i", in_path,
            "-f", "f32le", "-ac", "2", "-ar", str(_SR), "-"
        ])
        wav = np.frombuffer(raw, dtype=np.float32).reshape(-1, 2).T.copy()
        total = wav.shape[1]
        dur_s = float(total) / float(_SR)
        peak = float(np.max(np.abs(wav))) if total > 0 else 0.0
        if peak > 1e-6:
            wav /= peak

        step = _GEN_SIZE - _FADE
        n_chunks = max(1, math.ceil(max(0, total - _GEN_SIZE) / step) + 1)
        pad_len = _TRIM + (n_chunks - 1) * step + _GEN_SIZE + _TRIM
        padded = np.zeros((2, max(pad_len, total + 2 * _TRIM)), dtype=np.float32)
        padded[:, _TRIM : _TRIM + total] = wav
        out = np.zeros((2, total), dtype=np.float32)
        fade_in = np.linspace(0.0, 1.0, _FADE, dtype=np.float32)
        fade_out = 1.0 - fade_in
        inp_name = _VOCAL_SESS.get_inputs()[0].name

        _write_status(job_id, {{"state": "running", "stage": "infer", "done": 0, "total": n_chunks, "duration_sec": dur_s}})
        idx = 0
        while idx < n_chunks:
            if _is_cancelled(job_id):
                _write_status(job_id, {{"state": "cancelled"}})
                return
            b_end = min(n_chunks, idx + _BATCH_CHUNKS)
            b_count = b_end - idx
            with _GPU_LOCK:
                xs = []
                for j in range(idx, b_end):
                    start = j * step
                    seg = torch.from_numpy(padded[:, start : start + _CHUNK_SIZE]).cuda()
                    stft = torch.stft(seg, n_fft=_N_FFT, hop_length=_HOP, window=_WINDOW, center=True, return_complex=True)
                    spec = stft[:, :_DIM_F, :_DIM_T]
                    spec[:, :_ZERO_LOW_BINS, :] = 0
                    xs.append(torch.stack([spec[0].real, spec[0].imag, spec[1].real, spec[1].imag], dim=0))
                batch_np = torch.stack(xs, dim=0).cpu().numpy()
                ys = _run_vocal_batch(inp_name, batch_np)
                gens = []
                for k in range(b_count):
                    full = torch.zeros((2, _N_FFT // 2 + 1, _DIM_T), dtype=torch.complex64, device="cuda")
                    y_t = torch.from_numpy(ys[k]).cuda()
                    full[0, :_DIM_F, :] = torch.complex(y_t[0], y_t[1])
                    full[1, :_DIM_F, :] = torch.complex(y_t[2], y_t[3])
                    rec = torch.istft(full, n_fft=_N_FFT, hop_length=_HOP, window=_WINDOW, center=True, length=_CHUNK_SIZE)
                    gens.append(rec[:, _TRIM : _TRIM + _GEN_SIZE].cpu().numpy())

            for k, gen in enumerate(gens):
                j = idx + k
                dst_start = j * step
                dst_end = min(dst_start + _GEN_SIZE, total)
                copy_n = dst_end - dst_start
                if j > 0 and copy_n > 0:
                    fn = min(_FADE, copy_n)
                    out[:, dst_start : dst_start + fn] = (
                        out[:, dst_start : dst_start + fn] * fade_out[:fn] + gen[:, :fn] * fade_in[:fn]
                    )
                    if copy_n > fn:
                        out[:, dst_start + fn : dst_end] = gen[:, fn:copy_n]
                elif copy_n > 0:
                    out[:, dst_start:dst_end] = gen[:, :copy_n]
            idx = b_end
            _write_status(job_id, {{"state": "running", "stage": "infer", "done": idx, "total": n_chunks, "duration_sec": dur_s}})

        if _is_cancelled(job_id):
            _write_status(job_id, {{"state": "cancelled"}})
            return

        if peak > 1e-6:
            out *= peak
        _write_status(job_id, {{"state": "running", "stage": "encode", "done": n_chunks, "total": n_chunks, "duration_sec": dur_s}})
        pcm_bytes = np.clip(out.T, -1.0, 1.0).astype(np.float32).tobytes()
        proc = subprocess.Popen(
            ["ffmpeg", "-y", "-v", "error", "-f", "f32le", "-ac", "2", "-ar", str(_SR), "-i", "-",
             "-b:a", "192k", "-compression_level", "5", out_path],
            stdin=subprocess.PIPE,
        )
        proc.communicate(pcm_bytes)
        if proc.returncode != 0:
            raise RuntimeError("ffmpeg MP3 encode failed")
        _write_status(job_id, {{"state": "done", "duration_sec": dur_s}})
    except Exception as e:
        _write_status(job_id, {{"state": "error", "error": str(e)}})

def _upscale_worker(job_id, target_w, target_h):
    try:
        in_path = f"/content/jobs/{{job_id}}/in.img"
        out_path = f"/content/jobs/{{job_id}}/out.png"
        _write_status(job_id, {{"state": "running"}})
        img = Image.open(in_path).convert("RGB")
        rgb = np.asarray(img, dtype=np.float32) / 255.0
        h, w, _ = rgb.shape
        scale = 4
        tile = 512
        pad = 16
        out = np.zeros((h * scale, w * scale, 3), dtype=np.float32)
        inp_name = _UPSCALE_SESS.get_inputs()[0].name
        with _GPU_LOCK:
            for y0 in range(0, h, tile):
                y1 = min(y0 + tile, h)
                py0, py1 = max(0, y0 - pad), min(h, y1 + pad)
                for x0 in range(0, w, tile):
                    x1 = min(x0 + tile, w)
                    px0, px1 = max(0, x0 - pad), min(w, x1 + pad)
                    patch = rgb[py0:py1, px0:px1, :]
                    ph, pw, _ = patch.shape
                    eh, ew = ph + (ph % 2), pw + (pw % 2)
                    if eh != ph or ew != pw:
                        patch = np.pad(patch, ((0, eh - ph), (0, ew - pw), (0, 0)), mode="edge")
                    x = np.transpose(patch, (2, 0, 1))[None, ...]
                    y = _UPSCALE_SESS.run(None, {{inp_name: x}})[0][0]
                    y = np.transpose(np.clip(y, 0.0, 1.0), (1, 2, 0))
                    cy0, cx0 = (y0 - py0) * scale, (x0 - px0) * scale
                    out[y0 * scale : y1 * scale, x0 * scale : x1 * scale, :] = y[
                        cy0 : cy0 + (y1 - y0) * scale, cx0 : cx0 + (x1 - x0) * scale, :
                    ]
        up = Image.fromarray((out * 255.0 + 0.5).astype(np.uint8))
        if up.size[0] > target_w or up.size[1] > target_h:
            up = up.resize((target_w, target_h), Image.Resampling.LANCZOS)
        fw, fh = up.size
        up.save(out_path, format="PNG")
        _write_status(job_id, {{"state": "done", "width": fw, "height": fh}})
    except Exception as e:
        _write_status(job_id, {{"state": "error", "error": str(e)}})

def submit_vocal_job(job_id):
    _write_status(job_id, {{"state": "queued"}})
    _POOL.submit(_vocal_worker, job_id)

def submit_upscale_job(job_id, target_w={target_w}, target_h={target_h}):
    _write_status(job_id, {{"state": "queued"}})
    _POOL.submit(_upscale_worker, job_id, target_w, target_h)

print("SINGALONG_COLAB_READY")
"#,
        vocal_url = VOCAL_MODEL_URL,
        vocal_sha = VOCAL_MODEL_SHA256,
        upscale_url = UPSCALE_MODEL_URL,
        upscale_sha = UPSCALE_MODEL_SHA256,
        target_w = TARGET_2K_WIDTH,
        target_h = TARGET_2K_HEIGHT,
    )
}

// --------------------------------------------------------------------------- Active Runtime & Manager

struct ActiveRuntime {
    name: String,
    gpu: String,
    conn: RwLock<ConnectionInfo>,
    kernel: tokio::sync::Mutex<JupyterKernel>,
    vocal_sem: Semaphore,
    upscale_sem: Semaphore,
}

impl ActiveRuntime {
    async fn fresh_conn(&self) -> Result<ConnectionInfo, String> {
        {
            let cur = self.conn.read().await;
            if now_epoch_secs() + 300 < cur.expire_epoch {
                return Ok(cur.clone());
            }
        }
        let (access_token, project_id) = colab_auth::get_access_token().await?;
        let rt = get_runtime_api(&access_token, &project_id, &self.name).await?;
        let fresh = parse_connection_info(&rt)?;
        *self.conn.write().await = fresh.clone();
        Ok(fresh)
    }

    async fn ensure_dir(&self, remote_dir: &str) -> Result<(), String> {
        let conn = self.fresh_conn().await?;
        let r = http_client()
            .put(format!("{}/api/contents/{}", conn.url, remote_dir.trim_start_matches('/')))
            .header("X-Colab-Runtime-Proxy-Token", &conn.token)
            .header("Content-Type", "application/json")
            .body(json!({ "type": "directory" }).to_string())
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| format!("Colab mkdir {} failed: {}", remote_dir, e))?;
        if !r.status().is_success() && r.status().as_u16() != 409 {
            return Err(format!(
                "Colab mkdir {} HTTP {}: {}",
                remote_dir,
                r.status().as_u16(),
                r.text().await.unwrap_or_default()
            ));
        }
        Ok(())
    }

    async fn upload_bytes(&self, remote_path: &str, bytes: &[u8]) -> Result<(), String> {
        if bytes.len() > MAX_UPLOAD_BYTES {
            return Err(format!(
                "File too large for single Colab upload ({} MB > {} MB)",
                bytes.len() / (1024 * 1024),
                MAX_UPLOAD_BYTES / (1024 * 1024)
            ));
        }
        let conn = self.fresh_conn().await?;
        let b64 = BASE64_STD.encode(bytes);
        let r = http_client()
            .put(format!(
                "{}/api/contents/{}",
                conn.url,
                remote_path.trim_start_matches('/')
            ))
            .header("X-Colab-Runtime-Proxy-Token", &conn.token)
            .header("Content-Type", "application/json")
            .body(
                json!({
                    "type": "file",
                    "format": "base64",
                    "content": b64,
                })
                .to_string(),
            )
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .map_err(|e| format!("Colab upload failed: {}", e))?;
        if !r.status().is_success() {
            return Err(format!(
                "Colab upload HTTP {}: {}",
                r.status().as_u16(),
                r.text().await.unwrap_or_default()
            ));
        }
        Ok(())
    }

    async fn download_bytes(&self, remote_path: &str) -> Result<Vec<u8>, String> {
        let conn = self.fresh_conn().await?;
        let r = http_client()
            .get(format!(
                "{}/files/{}",
                conn.url,
                remote_path.trim_start_matches('/')
            ))
            .header("X-Colab-Runtime-Proxy-Token", &conn.token)
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .map_err(|e| format!("Colab download failed: {}", e))?;
        if !r.status().is_success() {
            return Err(format!(
                "Colab download {} HTTP {}",
                remote_path,
                r.status().as_u16()
            ));
        }
        r.bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|e| format!("Colab download read failed: {}", e))
    }

    async fn exec_short(&self, code: &str) -> Result<String, String> {
        let mut k = self.kernel.lock().await;
        k.execute(code, Duration::from_secs(30)).await
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuntimePhase {
    Idle,
    Starting,
    Ready,
    Stopping,
}

impl RuntimePhase {
    fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Stopping => "stopping",
        }
    }
}

struct ManagerState {
    leases: HashSet<String>,
    in_flight_jobs: usize,
    runtime: Option<Arc<ActiveRuntime>>,
    phase: RuntimePhase,
    starting_notify: Option<Arc<Notify>>,
    cooldown_until: Option<Instant>,
    last_activity: Instant,
    generation: u64,
    mcp_lease_gen: u64,
    last_runtime_error: Option<String>,
}

impl Default for ManagerState {
    fn default() -> Self {
        Self {
            leases: HashSet::new(),
            in_flight_jobs: 0,
            runtime: None,
            phase: RuntimePhase::Idle,
            starting_notify: None,
            cooldown_until: None,
            last_activity: Instant::now(),
            generation: 0,
            mcp_lease_gen: 0,
            last_runtime_error: None,
        }
    }
}

static MANAGER: OnceLock<Mutex<ManagerState>> = OnceLock::new();
static ACTIVE_MCP_WORKERS: AtomicUsize = AtomicUsize::new(0);

fn manager() -> &'static Mutex<ManagerState> {
    MANAGER.get_or_init(|| Mutex::new(ManagerState::default()))
}

fn broadcast_status() {
    crate::live_events::publish(crate::live_events::LiveEvent::ColabStatusChanged);
}

/// True when Google Colab is connected and eligible to handle batch GPU work.
pub fn is_available() -> bool {
    colab_auth::is_connected()
}

/// True when at least one explicit batch lease is held or a Colab runtime is currently warm.
pub fn is_batch_gpu_active() -> bool {
    let g = manager().lock().unwrap_or_else(|e| e.into_inner());
    !g.leases.is_empty() || g.runtime.is_some() || g.phase == RuntimePhase::Starting
}

/// Combined auth + live runtime status returned by `GET /api/colab/status`.
pub fn status_json() -> Value {
    let mut base = colab_auth::status_json();
    let rt_info = {
        let g = manager().lock().unwrap_or_else(|e| e.into_inner());
        json!({
            "active": g.runtime.is_some() || g.phase == RuntimePhase::Starting,
            "phase": g.phase.as_str(),
            "name": g.runtime.as_ref().map(|r| r.name.clone()),
            "gpu": g.runtime.as_ref().map(|r| r.gpu.clone()),
            "in_flight_jobs": g.in_flight_jobs,
            "active_leases": g.leases.len(),
            "last_error": g.last_runtime_error.clone(),
        })
    };
    if let Some(obj) = base.as_object_mut() {
        obj.insert("runtime".into(), rt_info);
    }
    base
}

/// Acquire a named batch lease (e.g. `"batch:<id>"` or `"mcp:manual"`).
/// When `prewarm` is false (the default for batches), the lease is armed lazily without booting a
/// Colab GPU VM until the first actual `remove_vocals` or 1K->2K upscale job runs.
pub fn acquire_lease(lease_id: &str, prewarm: bool) {
    if !colab_auth::is_connected() {
        return;
    }
    let should_prewarm = {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        g.leases.insert(lease_id.to_string());
        g.last_activity = Instant::now();
        g.generation = g.generation.wrapping_add(1);
        prewarm && g.runtime.is_none() && g.phase != RuntimePhase::Starting
    };
    broadcast_status();
    if should_prewarm {
        tokio::spawn(async {
            if let Err(e) = ensure_runtime().await {
                log::warn(&format!("colab: background pre-warm skipped: {}", e));
            }
        });
    }
}

/// Release a named batch lease. If no leases and no in-flight jobs remain, tears down the Colab
/// runtime immediately so zero Compute Units are spent idle.
pub fn release_lease(lease_id: &str) {
    let should_teardown = {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        let removed = g.leases.remove(lease_id);
        if !removed && !g.leases.is_empty() {
            return;
        }
        g.generation = g.generation.wrapping_add(1);
        g.leases.is_empty() && g.in_flight_jobs == 0 && (g.runtime.is_some() || g.phase == RuntimePhase::Starting)
    };
    broadcast_status();
    if should_teardown {
        tokio::spawn(async {
            teardown_if_unused().await;
        });
    }
}

/// Explicit MCP batch start (`colab_batch_gpu(action="start")`): arms the `"mcp:manual"` batch
/// lease **lazily** (no GPU VM is created until the first `remove_vocals` or 1K->2K upscale job
/// arrives). An active VM automatically stops after 5 minutes idle while keeping the lease armed
/// across waves, and a 45-minute inactivity failsafe releases forgotten leases.
pub async fn mcp_batch_start() -> Value {
    if !colab_auth::is_connected() {
        return json!({
            "started": false,
            "connected": false,
            "message": "Google Colab is not connected in Sing-Along Studio Settings; jobs will run locally.",
        });
    }
    let mcp_gen = {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        g.leases.insert("mcp:manual".to_string());
        g.last_activity = Instant::now();
        g.generation = g.generation.wrapping_add(1);
        g.mcp_lease_gen = g.mcp_lease_gen.wrapping_add(1);
        g.mcp_lease_gen
    };
    broadcast_status();
    // Failsafe watchdog: if an external agent crashes without calling `stop`, auto-release the
    // MCP batch lease after 45 minutes of total inactivity.
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let expired = {
                let g = manager().lock().unwrap_or_else(|e| e.into_inner());
                if g.mcp_lease_gen != mcp_gen || !g.leases.contains("mcp:manual") {
                    return;
                }
                g.in_flight_jobs == 0 && g.last_activity.elapsed() >= MCP_LEASE_MAX_LIFETIME
            };
            if expired {
                log::info("colab: MCP batch lease inactive for 45 min — releasing forgotten lease");
                release_lease("mcp:manual");
                return;
            }
        }
    });
    json!({
        "started": true,
        "connected": true,
        "lazy": true,
        "idle_runtime_timeout_seconds": IDLE_RUNTIME_TIMEOUT.as_secs(),
        "status": status_json(),
    })
}

/// Explicit MCP batch stop (`colab_batch_gpu(action="stop")`): immediately releases the MCP lease
/// and deletes the Colab runtime (or marks it for deletion as soon as any last job completes).
pub async fn mcp_batch_stop() -> Value {
    release_lease("mcp:manual");
    teardown_if_unused().await;
    json!({
        "stopped": true,
        "status": status_json(),
    })
}

/// Immediately stop and delete any active Colab runtime (called from Settings "Stop GPU now",
/// Disconnect, and app shutdown).
pub async fn stop_now() {
    let runtime = {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        g.leases.clear();
        g.generation = g.generation.wrapping_add(1);
        g.phase = RuntimePhase::Stopping;
        g.runtime.take()
    };
    broadcast_status();
    if let Some(rt) = runtime {
        destroy_runtime(rt).await;
    }
    {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        if g.runtime.is_none() && g.phase == RuntimePhase::Stopping {
            g.phase = RuntimePhase::Idle;
        }
    }
    broadcast_status();
}

/// Synchronous shutdown hook called when the desktop window closes or `--server` receives Ctrl+C.
pub fn shutdown_blocking() {
    let has_rt = {
        let g = manager().lock().unwrap_or_else(|e| e.into_inner());
        g.runtime.is_some()
    };
    if !has_rt {
        return;
    }
    if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        let _ = rt.block_on(tokio::time::timeout(Duration::from_secs(6), stop_now()));
    }
}

async fn teardown_if_unused() {
    let runtime = {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        if !g.leases.is_empty() || g.in_flight_jobs > 0 {
            return;
        }
        let Some(rt) = g.runtime.take() else {
            return;
        };
        g.phase = RuntimePhase::Stopping;
        rt
    };
    broadcast_status();
    destroy_runtime(runtime).await;
    {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        if g.runtime.is_none() && g.phase == RuntimePhase::Stopping {
            g.phase = RuntimePhase::Idle;
        }
    }
    broadcast_status();
}

/// Tear down a warm Colab GPU VM that has been idle for `IDLE_RUNTIME_TIMEOUT` (5 minutes)
/// **without** clearing `leases`. Active batch leases remain armed so the next GPU job in a
/// subsequent wave seamlessly re-provisions a fresh runtime.
async fn teardown_idle_runtime(expected_gen: Option<u64>) {
    let runtime = {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(gen) = expected_gen {
            if g.generation != gen {
                return;
            }
        }
        if g.in_flight_jobs > 0 || g.last_activity.elapsed() < IDLE_RUNTIME_TIMEOUT {
            return;
        }
        let Some(rt) = g.runtime.take() else {
            return;
        };
        g.phase = RuntimePhase::Stopping;
        rt
    };
    log::info(&format!(
        "colab: {} ({}) idle for {}s — stopping GPU VM (batch lease preserved for next wave)",
        runtime.name,
        runtime.gpu,
        IDLE_RUNTIME_TIMEOUT.as_secs()
    ));
    broadcast_status();
    destroy_runtime(runtime).await;
    {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        if g.runtime.is_none() && g.phase == RuntimePhase::Stopping {
            g.phase = RuntimePhase::Idle;
        }
    }
    broadcast_status();
}

async fn destroy_runtime(rt: Arc<ActiveRuntime>) {
    {
        let mut k = rt.kernel.lock().await;
        k.close().await;
    }
    match colab_auth::get_access_token().await {
        Ok((token, project_id)) => {
            if let Err(e) = delete_runtime_api(&token, &project_id, &rt.name).await {
                log::warn(&format!("colab: failed to delete runtime {}: {}", rt.name, e));
            } else {
                log::info(&format!(
                    "colab: deleted {} ({}) cleanly — GPU stopped",
                    rt.name, rt.gpu
                ));
            }
        }
        Err(e) => {
            log::warn(&format!(
                "colab: could not get token to delete runtime {}: {}",
                rt.name, e
            ));
        }
    }
}

fn invalidate_runtime(failed_name: &str, reason: &str) {
    let removed = {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        g.last_runtime_error = Some(reason.to_string());
        if g.runtime.as_ref().is_some_and(|r| r.name == failed_name) {
            g.phase = RuntimePhase::Idle;
            g.cooldown_until = Some(Instant::now() + FAILURE_COOLDOWN);
            g.runtime.take()
        } else {
            None
        }
    };
    broadcast_status();
    if let Some(rt) = removed {
        tokio::spawn(async move {
            destroy_runtime(rt).await;
        });
    }
}

async fn ensure_runtime() -> Result<Arc<ActiveRuntime>, String> {
    if !colab_auth::is_connected() {
        return Err("Google Colab is not connected".into());
    }

    loop {
        let wait_notify = {
            let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(rt) = g.runtime.clone() {
                return Ok(rt);
            }
            if let Some(until) = g.cooldown_until {
                if Instant::now() < until {
                    return Err(g
                        .last_runtime_error
                        .clone()
                        .unwrap_or_else(|| "Colab GPU temporarily unavailable (cooldown)".into()));
                }
                g.cooldown_until = None;
            }
            if let Some(n) = g.starting_notify.clone() {
                Some(n)
            } else {
                let notify = Arc::new(Notify::new());
                g.starting_notify = Some(notify);
                g.phase = RuntimePhase::Starting;
                g.last_runtime_error = None;
                None
            }
        };

        if let Some(notify) = wait_notify {
            notify.notified().await;
            continue;
        }

        // We won the start slot — provision & bootstrap one runtime.
        broadcast_status();
        let res = provision_and_bootstrap().await;
        let (notify, still_needed) = {
            let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
            let notify = g.starting_notify.take();
            match &res {
                Ok(rt) => {
                    g.runtime = Some(rt.clone());
                    g.phase = RuntimePhase::Ready;
                    g.last_activity = Instant::now();
                    g.last_runtime_error = None;
                    let needed = !g.leases.is_empty() || g.in_flight_jobs > 0;
                    (notify, needed)
                }
                Err(err) => {
                    g.phase = RuntimePhase::Idle;
                    g.cooldown_until = Some(Instant::now() + FAILURE_COOLDOWN);
                    g.last_runtime_error = Some(err.clone());
                    (notify, true)
                }
            }
        };
        if let Some(n) = notify {
            n.notify_waiters();
        }
        broadcast_status();

        let rt = res?;
        if !still_needed {
            // All leases were released while we were booting — tear down immediately!
            tokio::spawn(async {
                teardown_if_unused().await;
            });
            return Err("Colab batch lease released during startup".into());
        }
        spawn_keepalive(rt.clone());
        return Ok(rt);
    }
}

async fn provision_and_bootstrap() -> Result<Arc<ActiveRuntime>, String> {
    let started = Instant::now();
    let (token, project_id) = colab_auth::get_access_token().await?;
    let specs = list_runtime_specs(&token, &project_id).await?;
    let candidates = preferred_gpu_specs(&specs);
    if candidates.is_empty() {
        return Err("No eligible GPU runtime specs on this Colab account".into());
    }
    let eligible_names: Vec<String> = candidates.iter().map(|c| c.accelerator.clone()).collect();
    colab_auth::update_account_metadata(
        colab_auth::load_token().and_then(|t| t.subscription_tier),
        eligible_names,
    );

    let mut created: Option<(String, String, ConnectionInfo)> = None;
    let mut last_err = String::new();
    for spec in &candidates {
        match create_runtime_api(&token, &project_id, spec).await {
            Ok((name, conn)) => {
                log::info(&format!(
                    "colab: provisioned {} ({}) in {:.1}s",
                    name,
                    spec.accelerator,
                    started.elapsed().as_secs_f64()
                ));
                created = Some((name, spec.accelerator.clone(), conn));
                break;
            }
            Err(e) => {
                log::warn(&format!("colab: {} unavailable: {}", spec.accelerator, e));
                last_err = e;
            }
        }
    }
    let (name, gpu, conn) = created.ok_or_else(|| {
        if last_err.is_empty() {
            "Failed to provision any Colab GPU runtime".into()
        } else {
            last_err
        }
    })?;

    let boot_res = async {
        let mut kernel = JupyterKernel::connect(&conn).await?;
        let out = kernel
            .execute(&bootstrap_python(), Duration::from_secs(180))
            .await?;
        if !out.contains("SINGALONG_COLAB_READY") {
            return Err("Colab bootstrap did not reach ready marker".into());
        }
        Ok::<JupyterKernel, String>(kernel)
    }
    .await;

    let kernel = match boot_res {
        Ok(k) => k,
        Err(e) => {
            // Never leak a runtime if bootstrap failed!
            let _ = delete_runtime_api(&token, &project_id, &name).await;
            return Err(e);
        }
    };

    log::info(&format!(
        "colab: {} ({}) bootstrapped & CUDA-ready in {:.1}s",
        name,
        gpu,
        started.elapsed().as_secs_f64()
    ));

    Ok(Arc::new(ActiveRuntime {
        name,
        gpu,
        conn: RwLock::new(conn),
        kernel: tokio::sync::Mutex::new(kernel),
        vocal_sem: Semaphore::new(MAX_COLAB_VOCAL_CONCURRENCY),
        upscale_sem: Semaphore::new(MAX_COLAB_UPSCALE_CONCURRENCY),
    }))
}

fn spawn_keepalive(rt: Arc<ActiveRuntime>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(45)).await;
            let (still_current, idle_expired) = {
                let g = manager().lock().unwrap_or_else(|e| e.into_inner());
                let current = g
                    .runtime
                    .as_ref()
                    .is_some_and(|cur| Arc::ptr_eq(cur, &rt));
                let expired = current
                    && g.in_flight_jobs == 0
                    && g.last_activity.elapsed() >= IDLE_RUNTIME_TIMEOUT;
                (current, expired)
            };
            if !still_current {
                return;
            }
            if idle_expired {
                teardown_idle_runtime(None).await;
                return;
            }
            if let Err(e) = rt.fresh_conn().await {
                log::warn(&format!("colab: proxy token refresh failed: {}", e));
                invalidate_runtime(&rt.name, &e);
                return;
            }
            let ping_ok = {
                let mut k = rt.kernel.lock().await;
                k.handshake().await.is_ok()
            };
            if !ping_ok {
                log::warn(&format!("colab: keep-alive lost connection to {}", rt.name));
                invalidate_runtime(&rt.name, "Colab runtime disconnected");
                return;
            }
        }
    });
}

// --------------------------------------------------------------------------- Job Execution Guard

struct JobGuard {
    auto_batch_grace: bool,
}

impl JobGuard {
    fn begin(auto_batch_grace: bool) -> Self {
        let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
        g.in_flight_jobs += 1;
        g.last_activity = Instant::now();
        g.generation = g.generation.wrapping_add(1);
        drop(g);
        broadcast_status();
        Self { auto_batch_grace }
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        enum DropAction {
            None,
            TeardownNow,
            AutoBatchGrace(u64),
            IdleVmTimer(u64),
        }
        let action = {
            let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
            g.in_flight_jobs = g.in_flight_jobs.saturating_sub(1);
            g.last_activity = Instant::now();
            g.generation = g.generation.wrapping_add(1);
            if g.in_flight_jobs == 0 && g.runtime.is_some() {
                if g.leases.is_empty() {
                    if self.auto_batch_grace {
                        DropAction::AutoBatchGrace(g.generation)
                    } else {
                        DropAction::TeardownNow
                    }
                } else {
                    DropAction::IdleVmTimer(g.generation)
                }
            } else {
                DropAction::None
            }
        };
        broadcast_status();
        match action {
            DropAction::None => {}
            DropAction::TeardownNow => {
                tokio::spawn(async {
                    teardown_if_unused().await;
                });
            }
            DropAction::AutoBatchGrace(gen) => {
                tokio::spawn(async move {
                    tokio::time::sleep(AUTO_BATCH_GRACE).await;
                    let still_idle = {
                        let g = manager().lock().unwrap_or_else(|e| e.into_inner());
                        g.generation == gen && g.leases.is_empty() && g.in_flight_jobs == 0
                    };
                    if still_idle {
                        teardown_if_unused().await;
                    }
                });
            }
            DropAction::IdleVmTimer(gen) => {
                tokio::spawn(async move {
                    tokio::time::sleep(IDLE_RUNTIME_TIMEOUT).await;
                    teardown_idle_runtime(Some(gen)).await;
                });
            }
        }
    }
}

/// Decide whether a batch-eligible job should attempt Colab GPU:
/// - Must be connected in Settings (`colab_auth::is_connected()`).
/// - Either an explicit batch lease is held (`batch_prep` or `colab_batch_gpu("start")`),
///   OR a Colab runtime is already warm,
///   OR `allow_auto_batch` is true and ≥ 2 MCP jobs are active concurrently.
fn should_use_colab(allow_auto_batch: bool) -> (bool, bool) {
    if !colab_auth::is_connected() {
        return (false, false);
    }
    let (has_lease, has_rt, cooled_down) = {
        let g = manager().lock().unwrap_or_else(|e| e.into_inner());
        let cooled = g
            .cooldown_until
            .is_some_and(|until| Instant::now() < until);
        (
            !g.leases.is_empty(),
            g.runtime.is_some() || g.phase == RuntimePhase::Starting,
            cooled,
        )
    };
    if cooled_down && !has_rt {
        return (false, false);
    }
    if has_lease || has_rt {
        return (true, !has_lease);
    }
    if allow_auto_batch && ACTIVE_MCP_WORKERS.load(Ordering::Acquire) >= 2 {
        return (true, true);
    }
    (false, false)
}

/// Guard tracking concurrent MCP vocal/upscale callers for auto-batch detection.
struct McpWorkerCounter;
impl McpWorkerCounter {
    fn enter() -> Self {
        ACTIVE_MCP_WORKERS.fetch_add(1, Ordering::AcqRel);
        Self
    }
}
impl Drop for McpWorkerCounter {
    fn drop(&mut self) {
        ACTIVE_MCP_WORKERS.fetch_sub(1, Ordering::AcqRel);
    }
}

// --------------------------------------------------------------------------- Public GPU Operations

/// Attempt vocal removal on the active Google Colab GPU runtime.
/// Returns:
/// - `Ok(Some(outcome))` when Colab completed the song cleanly
/// - `Ok(None)` when Colab is not active/eligible or failed and caller should fall back locally
/// - `Err(vocals::CANCELLED_ERROR)` when the job was explicitly cancelled
pub async fn try_remove_vocals(
    input: &Path,
    job_id: &str,
    allow_auto_batch: bool,
) -> Result<Option<VocalRemovalOutcome>, String> {
    let _mcp_counter = allow_auto_batch.then(McpWorkerCounter::enter);
    let (use_colab, is_auto) = should_use_colab(allow_auto_batch);
    if !use_colab {
        return Ok(None);
    }

    let is_cancelled = || !job_id.is_empty() && crate::jobs::cancel_requested(job_id);
    if is_cancelled() {
        return Err(crate::vocals::CANCELLED_ERROR.to_string());
    }

    let bytes = match tokio::fs::read(input).await {
        Ok(b) if b.len() <= MAX_UPLOAD_BYTES => b,
        Ok(_) => return Ok(None), // >45 MB -> handle locally
        Err(_) => return Ok(None),
    };

    let _job_guard = JobGuard::begin(is_auto);
    if !job_id.is_empty() {
        crate::jobs::update(job_id, "מתחבר ל-Google Colab GPU...", None);
    }
    let rt = match ensure_runtime().await {
        Ok(r) => r,
        Err(e) => {
            log::warn(&format!("colab: vocal fallback to local ONNX: {}", e));
            return Ok(None);
        }
    };

    let wait_start = Instant::now();
    if !job_id.is_empty() && rt.vocal_sem.available_permits() == 0 {
        crate::jobs::update(job_id, "ממתין בתור ל-Colab GPU...", None);
    }
    let _permit = match rt.vocal_sem.acquire().await {
        Ok(p) => p,
        Err(_) => return Ok(None),
    };
    let queue_wait_ms = wait_start.elapsed().as_millis() as u64;
    if is_cancelled() {
        return Err(crate::vocals::CANCELLED_ERROR.to_string());
    }

    let remote_id = format!("v_{}", crate::telemetry::new_attempt_id().replace('-', ""));
    let run_res = run_remote_vocal(&rt, &remote_id, &bytes, job_id, &is_cancelled).await;
    // Always clean up remote scratch files
    let _ = rt
        .exec_short(&format!("cleanup_job({:?})", remote_id))
        .await;

    match run_res {
        Ok((mp3, duration_sec)) => Ok(Some(VocalRemovalOutcome {
            mp3,
            duration_sec,
            queue_wait_ms,
        })),
        Err(e) if e == crate::vocals::CANCELLED_ERROR => Err(e),
        Err(e) => {
            log::warn(&format!(
                "colab: remote vocal removal failed (falling back to local ONNX): {}",
                e
            ));
            if e.contains("404") || e.contains("WebSocket") || e.contains("disconnected") {
                invalidate_runtime(&rt.name, &e);
            }
            Ok(None)
        }
    }
}

async fn run_remote_vocal<F: Fn() -> bool>(
    rt: &Arc<ActiveRuntime>,
    remote_id: &str,
    audio_bytes: &[u8],
    job_id: &str,
    is_cancelled: &F,
) -> Result<(Vec<u8>, Option<f64>), String> {
    if !job_id.is_empty() {
        crate::jobs::update(
            job_id,
            &format!("מעלה שמע אל Colab {}...", rt.gpu),
            Some(0.02),
        );
    }
    let dir = format!("content/jobs/{}", remote_id);
    rt.ensure_dir(&dir).await?;
    rt.upload_bytes(&format!("{}/in.audio", dir), audio_bytes)
        .await?;
    if is_cancelled() {
        return Err(crate::vocals::CANCELLED_ERROR.to_string());
    }

    rt.exec_short(&format!("submit_vocal_job({:?})", remote_id))
        .await?;

    let status_path = format!("{}/status.json", dir);
    let deadline = Instant::now() + Duration::from_secs(300);
    let mut duration_sec: Option<f64> = None;

    loop {
        if is_cancelled() {
            let _ = rt
                .exec_short(&format!("cancel_job({:?})", remote_id))
                .await;
            return Err(crate::vocals::CANCELLED_ERROR.to_string());
        }
        if Instant::now() >= deadline {
            return Err("Colab vocal removal timed out after 300s".into());
        }
        tokio::time::sleep(Duration::from_millis(450)).await;
        let Ok(raw) = rt.download_bytes(&status_path).await else {
            continue;
        };
        let Ok(st) = serde_json::from_slice::<Value>(&raw) else {
            continue;
        };
        if let Some(d) = st.get("duration_sec").and_then(Value::as_f64) {
            duration_sec = Some(d);
        }
        match st.get("state").and_then(Value::as_str).unwrap_or("") {
            "done" => break,
            "cancelled" => return Err(crate::vocals::CANCELLED_ERROR.to_string()),
            "error" => {
                let err = st
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown remote error");
                return Err(format!("Colab vocal worker error: {}", err));
            }
            "running" => {
                if !job_id.is_empty() {
                    let stage = st.get("stage").and_then(Value::as_str).unwrap_or("");
                    let done = st.get("done").and_then(Value::as_u64).unwrap_or(0);
                    let total = st.get("total").and_then(Value::as_u64).unwrap_or(0);
                    match stage {
                        "decode" => crate::jobs::update(
                            job_id,
                            &format!("מפענח שמע ב-Colab {}...", rt.gpu),
                            Some(0.05),
                        ),
                        "encode" => crate::jobs::update(
                            job_id,
                            &format!("שומר קריוקי ב-Colab {}...", rt.gpu),
                            Some(0.95),
                        ),
                        _ if total > 0 => {
                            let frac = 0.08 + 0.85 * (done as f64 / total as f64);
                            crate::jobs::update(
                                job_id,
                                &format!("מסיר שירה ב-Colab {} ({} מתוך {})", rt.gpu, done, total),
                                Some(frac),
                            );
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    if !job_id.is_empty() {
        crate::jobs::update(job_id, "מוריד גרסת קריוקי מ-Colab...", Some(0.98));
    }
    let mp3 = rt.download_bytes(&format!("{}/out.mp3", dir)).await?;
    Ok((mp3, duration_sec))
}

/// Attempt 1K -> 2K background upscaling on the active Google Colab GPU runtime.
/// Returns `Some((width, height, png_bytes))` on success, or `None` to fall back to local ONNX.
pub async fn try_upscale_background(
    normalized_image_bytes: &[u8],
    allow_auto_batch: bool,
) -> Option<(usize, usize, Vec<u8>)> {
    let _mcp_counter = allow_auto_batch.then(McpWorkerCounter::enter);
    let (use_colab, is_auto) = should_use_colab(allow_auto_batch);
    if !use_colab || normalized_image_bytes.len() > MAX_UPLOAD_BYTES {
        return None;
    }

    let _job_guard = JobGuard::begin(is_auto);
    let rt = match ensure_runtime().await {
        Ok(r) => r,
        Err(e) => {
            log::warn(&format!("colab: upscale fallback to local ONNX: {}", e));
            return None;
        }
    };

    let _permit = rt.upscale_sem.acquire().await.ok()?;
    let remote_id = format!("u_{}", crate::telemetry::new_attempt_id().replace('-', ""));
    let res = run_remote_upscale(&rt, &remote_id, normalized_image_bytes).await;
    let _ = rt
        .exec_short(&format!("cleanup_job({:?})", remote_id))
        .await;

    match res {
        Ok(out) => Some(out),
        Err(e) => {
            log::warn(&format!(
                "colab: remote upscale failed (falling back to local ONNX): {}",
                e
            ));
            if e.contains("404") || e.contains("WebSocket") || e.contains("disconnected") {
                invalidate_runtime(&rt.name, &e);
            }
            None
        }
    }
}

async fn run_remote_upscale(
    rt: &Arc<ActiveRuntime>,
    remote_id: &str,
    img_bytes: &[u8],
) -> Result<(usize, usize, Vec<u8>), String> {
    let dir = format!("content/jobs/{}", remote_id);
    rt.ensure_dir(&dir).await?;
    rt.upload_bytes(&format!("{}/in.img", dir), img_bytes)
        .await?;
    rt.exec_short(&format!(
        "submit_upscale_job({:?}, {}, {})",
        remote_id, TARGET_2K_WIDTH, TARGET_2K_HEIGHT
    ))
    .await?;

    let status_path = format!("{}/status.json", dir);
    let deadline = Instant::now() + Duration::from_secs(120);
    let (fw, fh) = loop {
        if Instant::now() >= deadline {
            return Err("Colab upscale timed out after 120s".into());
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let Ok(raw) = rt.download_bytes(&status_path).await else {
            continue;
        };
        let Ok(st) = serde_json::from_slice::<Value>(&raw) else {
            continue;
        };
        match st.get("state").and_then(Value::as_str).unwrap_or("") {
            "done" => {
                let w = st
                    .get("width")
                    .and_then(Value::as_u64)
                    .unwrap_or(TARGET_2K_WIDTH as u64) as usize;
                let h = st
                    .get("height")
                    .and_then(Value::as_u64)
                    .unwrap_or(TARGET_2K_HEIGHT as u64) as usize;
                break (w, h);
            }
            "error" => {
                let err = st
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown remote error");
                return Err(format!("Colab upscale worker error: {}", err));
            }
            _ => {}
        }
    };

    let png = rt.download_bytes(&format!("{}/out.png", dir)).await?;
    Ok((fw, fh, png))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_l4_standard_then_t4_standard_over_expensive_or_ineligible_gpus() {
        let specs = vec![
            (
                RuntimeSpecKey {
                    variant: "VARIANT_GPU".into(),
                    accelerator: "A100".into(),
                    shape: "SHAPE_STANDARD".into(),
                },
                true,
            ),
            (
                RuntimeSpecKey {
                    variant: "VARIANT_GPU".into(),
                    accelerator: "L4".into(),
                    shape: "SHAPE_STANDARD".into(),
                },
                false, // not eligible -> skipped
            ),
            (
                RuntimeSpecKey {
                    variant: "VARIANT_GPU".into(),
                    accelerator: "T4".into(),
                    shape: "SHAPE_HIGHMEM".into(),
                },
                true,
            ),
            (
                RuntimeSpecKey {
                    variant: "VARIANT_GPU".into(),
                    accelerator: "T4".into(),
                    shape: "SHAPE_STANDARD".into(),
                },
                true,
            ),
        ];
        let ranked = preferred_gpu_specs(&specs);
        assert_eq!(ranked[0].accelerator, "T4");
        assert_eq!(ranked[0].shape, "SHAPE_STANDARD");
        assert_eq!(ranked[1].accelerator, "T4");
        assert_eq!(ranked[1].shape, "SHAPE_HIGHMEM");
        assert_eq!(ranked[2].accelerator, "A100");
    }

    #[test]
    fn bootstrap_script_contains_pinned_hashes_and_ready_marker() {
        let py = bootstrap_python();
        assert!(py.contains(VOCAL_MODEL_SHA256));
        assert!(py.contains(UPSCALE_MODEL_SHA256));
        assert!(py.contains("SINGALONG_COLAB_READY"));
    }

    #[test]
    fn idle_vm_timeout_is_five_minutes_and_mcp_lease_cap_is_45_minutes() {
        assert_eq!(IDLE_RUNTIME_TIMEOUT, Duration::from_secs(300));
        assert_eq!(MCP_LEASE_MAX_LIFETIME, Duration::from_secs(45 * 60));
    }

    #[tokio::test]
    async fn lazy_lease_and_idle_teardown_preserve_lease_until_explicit_release() {
        {
            let mut g = manager().lock().unwrap_or_else(|e| e.into_inner());
            g.leases.insert("test:lazy-batch".to_string());
            g.last_activity = Instant::now() - Duration::from_secs(600);
            g.generation = g.generation.wrapping_add(1);
        }
        assert!(is_batch_gpu_active());

        // Idle VM teardown must NOT drop active batch leases.
        teardown_idle_runtime(None).await;
        {
            let g = manager().lock().unwrap_or_else(|e| e.into_inner());
            assert!(g.leases.contains("test:lazy-batch"));
            assert_eq!(g.phase, RuntimePhase::Idle);
        }

        // Explicit release clears the lease cleanly.
        release_lease("test:lazy-batch");
        {
            let g = manager().lock().unwrap_or_else(|e| e.into_inner());
            assert!(!g.leases.contains("test:lazy-batch"));
        }
    }
}
