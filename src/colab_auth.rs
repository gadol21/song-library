//! OAuth 2.0 (PKCE) authentication and credential storage for the Google Colab API.
//!
//! Requests only the single least-privilege scope `https://www.googleapis.com/auth/colaboratory`
//! so the saved refresh token cannot access Gmail, Drive, Photos, Calendar, or other Google services.
//!
//! Files live under `<SINGALONG_HOME>` (next to `.env` and `ui-settings.json`):
//! - `colab-client.json`: Desktop OAuth client credentials (`client_id`, `client_secret`, `project_id`),
//!   either imported from Google Cloud Console's `client_secret.json` in Settings or overridden via
//!   `COLAB_CLIENT_ID` / `COLAB_CLIENT_SECRET` / `COLAB_PROJECT_ID` in `.env`.
//! - `colab-token.json`: Cached OAuth tokens, subscription tier, and eligible GPU list.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use crate::config;
use crate::log;

pub const COLAB_SCOPE: &str = "https://www.googleapis.com/auth/colaboratory";
const DEFAULT_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const DEFAULT_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const CLIENT_FILE: &str = "colab-client.json";
pub const TOKEN_FILE: &str = "colab-token.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ColabClientConfig {
    pub client_id: String,
    pub client_secret: String,
    pub project_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColabTokenStore {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: u64,
    #[serde(default)]
    pub subscription_tier: Option<String>,
    #[serde(default)]
    pub eligible_gpus: Vec<String>,
    #[serde(default)]
    pub refresh_token_expires_days: Option<f64>,
}

#[derive(Debug, Default)]
struct AuthUiState {
    login_pending: bool,
    last_error: Option<String>,
    cancel_login: Option<oneshot::Sender<()>>,
}

static FILE_LOCK: Mutex<()> = Mutex::new(());
static UI_STATE: OnceLock<Mutex<AuthUiState>> = OnceLock::new();
static REFRESH_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

fn ui_state() -> &'static Mutex<AuthUiState> {
    UI_STATE.get_or_init(|| Mutex::new(AuthUiState::default()))
}

fn refresh_lock() -> &'static tokio::sync::Mutex<()> {
    REFRESH_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn token_endpoint() -> String {
    std::env::var("COLAB_OAUTH_TOKEN_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_TOKEN_URL.to_string())
}

fn auth_endpoint() -> String {
    std::env::var("COLAB_OAUTH_AUTH_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_AUTH_URL.to_string())
}

fn client_path() -> Option<PathBuf> {
    config::try_paths().map(|p| p.home.join(CLIENT_FILE))
}

fn token_path() -> Option<PathBuf> {
    config::try_paths().map(|p| p.home.join(TOKEN_FILE))
}

fn write_json_atomic<T: Serialize>(path: &PathBuf, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)
        .and_then(|_| std::fs::rename(&tmp, path))
        .map_err(|e| e.to_string())
}

/// Parse Google Cloud Console's downloaded `client_secret.json` (`{"installed": {...}}` or
/// `{"web": {...}}`) or a flat `{ client_id, client_secret, project_id }` JSON object.
pub fn parse_client_json(
    raw: &str,
    project_override: Option<&str>,
) -> Result<ColabClientConfig, String> {
    let val: Value = serde_json::from_str(raw).map_err(|_| {
        "קובץ ה-JSON אינו תקין. הורד את client_secret.json מ-Google Cloud Console.".to_string()
    })?;
    let obj = val
        .get("installed")
        .or_else(|| val.get("web"))
        .unwrap_or(&val)
        .as_object()
        .ok_or("קובץ ה-JSON אינו כולל הגדרת OAuth Client תקינה.")?;

    let client_id = obj
        .get("client_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("חסר שדה client_id בקובץ ה-JSON.")?
        .to_string();
    let client_secret = obj
        .get("client_secret")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("חסר שדה client_secret בקובץ ה-JSON.")?
        .to_string();
    let project_id = project_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            obj.get("project_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .ok_or("חסר project_id בקובץ ה-JSON (ניתן להזין גם ידנית).")?
        .to_string();

    Ok(ColabClientConfig {
        client_id,
        client_secret,
        project_id,
    })
}

/// Load client config from `<SINGALONG_HOME>/colab-client.json`, falling back to `.env` vars.
pub fn load_client_config() -> Option<ColabClientConfig> {
    let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(path) = client_path() {
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(cfg) = parse_client_json(&text, None) {
                return Some(cfg);
            }
        }
    }
    let client_id = std::env::var("COLAB_CLIENT_ID").ok()?;
    let client_secret = std::env::var("COLAB_CLIENT_SECRET").ok()?;
    let project_id = std::env::var("COLAB_PROJECT_ID").ok()?;
    let client_id = client_id.trim().to_string();
    let client_secret = client_secret.trim().to_string();
    let project_id = project_id.trim().to_string();
    if client_id.is_empty() || client_secret.is_empty() || project_id.is_empty() {
        return None;
    }
    Some(ColabClientConfig {
        client_id,
        client_secret,
        project_id,
    })
}

/// Validate and save a Google Cloud Desktop OAuth client JSON to `<SINGALONG_HOME>/colab-client.json`.
pub fn save_client_config(cfg: &ColabClientConfig) -> Result<(), String> {
    let path = client_path().ok_or("תיקיית ההגדרות עדיין לא אותחלה")?;
    let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    write_json_atomic(&path, cfg)?;
    if let Ok(mut st) = ui_state().lock() {
        st.last_error = None;
    }
    Ok(())
}

pub fn load_token() -> Option<ColabTokenStore> {
    let path = token_path()?;
    let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let text = std::fs::read_to_string(path).ok()?;
    let tok: ColabTokenStore = serde_json::from_str(&text).ok()?;
    if tok.refresh_token.trim().is_empty() {
        return None;
    }
    Some(tok)
}

pub fn save_token(tok: &ColabTokenStore) -> Result<(), String> {
    let path = token_path().ok_or("תיקיית ההגדרות עדיין לא אותחלה")?;
    let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    write_json_atomic(&path, tok)
}

pub fn clear_token() {
    let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(path) = token_path() {
        let _ = std::fs::remove_file(path);
    }
}

/// Update cached account metadata (subscription tier + eligible GPU list) on the stored token.
pub fn update_account_metadata(tier: Option<String>, eligible_gpus: Vec<String>) {
    let Some(mut tok) = load_token() else {
        return;
    };
    tok.subscription_tier = tier;
    tok.eligible_gpus = eligible_gpus;
    let _ = save_token(&tok);
}

/// True when both OAuth client credentials and a saved refresh token exist.
pub fn is_connected() -> bool {
    load_client_config().is_some() && load_token().is_some()
}

pub fn set_last_error(err: Option<String>) {
    if let Ok(mut st) = ui_state().lock() {
        st.last_error = err;
    }
}

/// Return current authentication status for the Settings UI.
pub fn status_json() -> Value {
    let client = load_client_config();
    let token = load_token();
    let (login_pending, last_error) = ui_state()
        .lock()
        .map(|s| (s.login_pending, s.last_error.clone()))
        .unwrap_or((false, None));
    json!({
        "has_client": client.is_some(),
        "project_id": client.as_ref().map(|c| c.project_id.clone()),
        "connected": client.is_some() && token.is_some(),
        "subscription_tier": token.as_ref().and_then(|t| t.subscription_tier.clone()),
        "eligible_gpus": token.as_ref().map(|t| t.eligible_gpus.clone()).unwrap_or_default(),
        "refresh_token_expires_days": token.as_ref().and_then(|t| t.refresh_token_expires_days),
        "login_pending": login_pending,
        "last_error": last_error,
    })
}

/// Disconnect Google Colab: cancel any in-flight OAuth login, clear saved tokens, and clear error state.
pub fn disconnect() {
    if let Ok(mut st) = ui_state().lock() {
        if let Some(tx) = st.cancel_login.take() {
            let _ = tx.send(());
        }
        st.login_pending = false;
        st.last_error = None;
    }
    clear_token();
}

/// Compute RFC 7636 PKCE `S256` code challenge from a `code_verifier`.
pub fn pkce_s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

fn random_token(chunks: usize) -> String {
    let mut raw = String::new();
    for _ in 0..chunks {
        raw.push_str(&crate::telemetry::new_attempt_id().replace('-', ""));
    }
    raw
}

fn url_encode(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

/// Parse query parameters from the first line of a raw HTTP request (`GET /?code=...&state=... HTTP/1.1`).
fn parse_http_query(request: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(first_line) = request.lines().next() else {
        return out;
    };
    let Some(target) = first_line.split_whitespace().nth(1) else {
        return out;
    };
    let Some((_, query)) = target.split_once('?') else {
        return out;
    };
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            let decoded_k = percent_encoding::percent_decode_str(&k.replace('+', " "))
                .decode_utf8_lossy()
                .into_owned();
            let decoded_v = percent_encoding::percent_decode_str(&v.replace('+', " "))
                .decode_utf8_lossy()
                .into_owned();
            out.insert(decoded_k, decoded_v);
        }
    }
    out
}

fn callback_html(ok: bool, message: &str) -> String {
    let (title, accent) = if ok {
        ("Google Colab מחובר!", "#10b981")
    } else {
        ("החיבור ל-Google Colab נכשל", "#ef4444")
    };
    let body = format!(
        "<!DOCTYPE html><html lang=\"he\" dir=\"rtl\"><head><meta charset=\"UTF-8\">\
        <title>{title}</title><style>body{{font-family:system-ui,sans-serif;background:#0f172a;color:#f8fafc;\
        display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;}}\
        .card{{background:#1e293b;border:1px solid #334155;border-radius:16px;padding:2rem 2.5rem;\
        max-width:440px;text-align:center;box-shadow:0 20px 50px rgba(0,0,0,.4);}}\
        h1{{margin:0 0 .75rem;font-size:1.35rem;color:{accent};}}p{{margin:0;color:#cbd5e1;line-height:1.6;}}</style></head>\
        <body><div class=\"card\"><h1>{title}</h1><p>{message}</p></div></body></html>"
    );
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

/// Start a one-time localhost OAuth 2.0 browser sign-in flow (PKCE, single `colaboratory` scope).
/// Returns the Google authorization URL to open in the user's browser; the callback listener runs
/// in the background for up to 5 minutes and persists the token once consent completes.
pub async fn start_connect_flow() -> Result<String, String> {
    let cfg = load_client_config()
        .ok_or("יש לטעון קודם את קובץ ה-OAuth (client_secret.json) מ-Google Cloud Console.")?;

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("לא ניתן לפתוח פורט מקומי להתחברות: {}", e))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect_uri = format!("http://127.0.0.1:{}", port);

    let verifier = random_token(2); // 64 hex chars (valid RFC 7636 verifier)
    let challenge = pkce_s256_challenge(&verifier);
    let state = random_token(1);

    let auth_url = format!(
        "{}?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent&state={}&code_challenge={}&code_challenge_method=S256",
        auth_endpoint(),
        url_encode(&cfg.client_id),
        url_encode(&redirect_uri),
        url_encode(COLAB_SCOPE),
        url_encode(&state),
        url_encode(&challenge),
    );

    let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
    {
        let mut st = ui_state().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = st.cancel_login.take() {
            let _ = prev.send(());
        }
        st.login_pending = true;
        st.last_error = None;
        st.cancel_login = Some(cancel_tx);
    }

    tokio::spawn(async move {
        let outcome = tokio::select! {
            _ = &mut cancel_rx => {
                return;
            }
            _ = tokio::time::sleep(Duration::from_secs(300)) => {
                Err("פג הזמן להמתנה להתחברות ב-Google (5 דקות). נסה שוב.".to_string())
            }
            res = handle_oauth_callback(listener, cfg, redirect_uri, verifier, state) => res,
        };

        let mut st = ui_state().lock().unwrap_or_else(|e| e.into_inner());
        st.login_pending = false;
        st.cancel_login = None;
        match outcome {
            Ok(()) => {
                st.last_error = None;
                log::info("colab_auth: Google Colab OAuth connection completed");
            }
            Err(err) => {
                log::warn(&format!("colab_auth: OAuth login failed: {}", err));
                st.last_error = Some(err);
            }
        }
    });

    Ok(auth_url)
}

async fn handle_oauth_callback(
    listener: TcpListener,
    cfg: ColabClientConfig,
    redirect_uri: String,
    verifier: String,
    expected_state: String,
) -> Result<(), String> {
    // Ignore stray browser requests (like /favicon.ico) until we receive the OAuth callback.
    let (code, mut stream) = loop {
        let (mut sock, _) = listener.accept().await.map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 8192];
        let n = sock.read(&mut buf).await.unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]);
        let params = parse_http_query(&req);
        if let Some(err) = params.get("error") {
            let msg = format!("Google דחה את ההתחברות ({}).", err);
            let _ = sock.write_all(callback_html(false, &msg).as_bytes()).await;
            return Err(msg);
        }
        if let Some(code) = params.get("code") {
            let got_state = params.get("state").map(String::as_str).unwrap_or("");
            if got_state != expected_state {
                let msg = "אימות state נכשל — נסה להתחבר מחדש.".to_string();
                let _ = sock.write_all(callback_html(false, &msg).as_bytes()).await;
                return Err(msg);
            }
            break (code.clone(), sock);
        }
        // Respond 204 to favicon/probe requests and keep waiting.
        let _ = sock
            .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
            .await;
    };

    let exchange = exchange_code(&cfg, &code, &redirect_uri, &verifier).await;
    match exchange {
        Ok(mut tok) => {
            // Best-effort probe of subscription tier and eligible GPUs right away.
            if let Ok((tier, gpus)) =
                crate::colab::probe_account(&tok.access_token, &cfg.project_id).await
            {
                tok.subscription_tier = tier;
                tok.eligible_gpus = gpus;
            }
            save_token(&tok)?;
            let _ = stream
                .write_all(
                    callback_html(
                        true,
                        "החיבור הושלם! אפשר לסגור לשונית זו ולחזור אל Sing-Along Studio.",
                    )
                    .as_bytes(),
                )
                .await;
            Ok(())
        }
        Err(e) => {
            let _ = stream.write_all(callback_html(false, &e).as_bytes()).await;
            Err(e)
        }
    }
}

fn encode_form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

async fn exchange_code(
    cfg: &ColabClientConfig,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<ColabTokenStore, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let form_body = encode_form(&[
        ("code", code),
        ("client_id", cfg.client_id.as_str()),
        ("client_secret", cfg.client_secret.as_str()),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code"),
        ("code_verifier", verifier),
    ]);
    let resp = client
        .post(token_endpoint())
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(form_body)
        .send()
        .await
        .map_err(|e| format!("שגיאת רשת בהחלפת טוקן: {}", e))?;

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!(
            "החלפת טוקן נכשלה (HTTP {}): {}",
            status.as_u16(),
            body
        ));
    }
    let v: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let access_token = v
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or("חסר access_token בתגובת Google")?
        .to_string();
    let refresh_token = v
        .get("refresh_token")
        .and_then(Value::as_str)
        .ok_or("Google לא החזיר refresh_token. נסה לנתק ולהתחבר מחדש.")?
        .to_string();
    let expires_in = v.get("expires_in").and_then(Value::as_u64).unwrap_or(3600);
    let refresh_token_expires_days = v
        .get("refresh_token_expires_in")
        .and_then(Value::as_f64)
        .map(|s| (s / 86400.0 * 10.0).round() / 10.0);

    Ok(ColabTokenStore {
        access_token,
        refresh_token,
        expires_at: now_epoch_secs() + expires_in,
        subscription_tier: None,
        eligible_gpus: Vec::new(),
        refresh_token_expires_days,
    })
}

/// Return a valid `(access_token, project_id)` pair, transparently refreshing expired access tokens.
pub async fn get_access_token() -> Result<(String, String), String> {
    let cfg = load_client_config().ok_or("Google Colab OAuth client is not configured")?;
    if let Some(tok) = load_token() {
        if now_epoch_secs() + 120 < tok.expires_at && !tok.access_token.is_empty() {
            return Ok((tok.access_token, cfg.project_id));
        }
    } else {
        return Err("Google Colab is not connected".into());
    }

    let _guard = refresh_lock().lock().await;
    // Re-check after acquiring lock in case another task already refreshed it.
    let mut tok = load_token().ok_or("Google Colab is not connected")?;
    if now_epoch_secs() + 120 < tok.expires_at && !tok.access_token.is_empty() {
        return Ok((tok.access_token, cfg.project_id));
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let form_body = encode_form(&[
        ("client_id", cfg.client_id.as_str()),
        ("client_secret", cfg.client_secret.as_str()),
        ("refresh_token", tok.refresh_token.as_str()),
        ("grant_type", "refresh_token"),
    ]);
    let resp = client
        .post(token_endpoint())
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(form_body)
        .send()
        .await
        .map_err(|e| format!("Failed to refresh Google Colab token: {}", e))?;

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        if body.contains("invalid_grant") {
            clear_token();
            set_last_error(Some(
                "פג תוקף החיבור ל-Google Colab — יש להתחבר מחדש בהגדרות.".into(),
            ));
        }
        return Err(format!(
            "Google Colab token refresh failed (HTTP {}): {}",
            status.as_u16(),
            body
        ));
    }
    let v: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    tok.access_token = v
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or("Missing access_token in refresh response")?
        .to_string();
    let expires_in = v.get("expires_in").and_then(Value::as_u64).unwrap_or(3600);
    tok.expires_at = now_epoch_secs() + expires_in;
    if let Some(new_refresh) = v.get("refresh_token").and_then(Value::as_str) {
        if !new_refresh.is_empty() {
            tok.refresh_token = new_refresh.to_string();
        }
    }
    save_token(&tok)?;
    Ok((tok.access_token, cfg.project_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_google_desktop_client_secret_json() {
        let raw = r#"{
            "installed": {
                "client_id": "12345.apps.googleusercontent.com",
                "project_id": "my-colab-proj",
                "client_secret": "GOCSPX-secret"
            }
        }"#;
        let cfg = parse_client_json(raw, None).unwrap();
        assert_eq!(cfg.client_id, "12345.apps.googleusercontent.com");
        assert_eq!(cfg.client_secret, "GOCSPX-secret");
        assert_eq!(cfg.project_id, "my-colab-proj");

        // Project override wins when provided
        let overridden = parse_client_json(raw, Some("override-proj")).unwrap();
        assert_eq!(overridden.project_id, "override-proj");
    }

    #[test]
    fn rejects_incomplete_client_json() {
        assert!(parse_client_json("{not json", None).is_err());
        assert!(parse_client_json(r#"{"installed":{"client_id":"a"}}"#, None).is_err());
        assert!(parse_client_json(
            r#"{"installed":{"client_id":"a","client_secret":"b"}}"#,
            None
        )
        .is_err());
    }

    #[test]
    fn pkce_challenge_matches_rfc_7636_vector() {
        // RFC 7636 Appendix B test vector
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            pkce_s256_challenge(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn parses_oauth_callback_query_params() {
        let req = "GET /?state=abc123&code=4%2F0AfJohX&scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fcolaboratory HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        let q = parse_http_query(req);
        assert_eq!(q.get("state").map(String::as_str), Some("abc123"));
        assert_eq!(q.get("code").map(String::as_str), Some("4/0AfJohX"));
    }
}
