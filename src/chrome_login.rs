//! Signing in to YouTube in a Chrome window of our own, to get cookies for yt-dlp when YouTube asks "Sign in to confirm
//! you're not a bot".
//!
//! Chrome (or Edge) is started with a profile folder of its own (`<home>/chrome-login`, so the sign-in is remembered and
//! the user's everyday browser is not touched). Google refuses sign-ins in browsers that are being controlled (the
//! DevTools port open, headless), so it is done in two steps: a plain Chrome window, visible, where the user signs in and
//! then CLOSES the window; then the same profile is opened headless with the DevTools port just to read its cookies
//! (`Storage.getCookies`; Chrome's on-disk encryption does not matter this way). They are written as a Netscape
//! cookies.txt, the format yt-dlp reads.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

use crate::config::paths;
use crate::log;

/// How long the user has to sign in
const LOGIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// After a failed or abandoned sign-in the window is not opened again for this long (a CSV import asks for cookies once per
/// song and must not pop a window up for each one)
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(10 * 60);

const START_URL: &str = "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fwww.youtube.com%2F";

/// Cookies that exist only once signed in to Google
const SIGN_IN_COOKIES: [&str; 3] = ["SAPISID", "__Secure-3PSID", "LOGIN_INFO"];

/// Held while a window is open; holds when the last failure was
static LOCK: tokio::sync::Mutex<Option<Instant>> = tokio::sync::Mutex::const_new(None);

/// The Chrome-family browser to use: `CHROME_PATH`, else the usual install places, Chrome before Edge
fn find_browser() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("CHROME_PATH").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    for var in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(var) {
            candidates.push(PathBuf::from(base).join("Google/Chrome/Application/chrome.exe"));
        }
    }
    for var in ["PROGRAMFILES(X86)", "PROGRAMFILES"] {
        if let Some(base) = std::env::var_os(var) {
            candidates.push(PathBuf::from(base).join("Microsoft/Edge/Application/msedge.exe"));
        }
    }
    for p in [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/microsoft-edge",
    ] {
        candidates.push(PathBuf::from(p));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// One cookie as the DevTools protocol describes it, as the Netscape cookies.txt line yt-dlp reads
fn netscape_line(c: &Value) -> Option<String> {
    let domain = c["domain"].as_str()?;
    let (name, value, path) = (
        c["name"].as_str()?,
        c["value"].as_str()?,
        c["path"].as_str().unwrap_or("/"),
    );
    // Tabs and newlines would break the line
    if [name, value, domain, path]
        .iter()
        .any(|s| s.contains(['\t', '\n', '\r']))
    {
        return None;
    }
    let expires = c["expires"]
        .as_f64()
        .filter(|e| *e > 0.0)
        .map(|e| e as i64)
        .unwrap_or(0);
    Some(format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}",
        domain,
        if domain.starts_with('.') {
            "TRUE"
        } else {
            "FALSE"
        },
        path,
        if c["secure"].as_bool().unwrap_or(false) {
            "TRUE"
        } else {
            "FALSE"
        },
        expires,
        name,
        value
    ))
}

fn wanted_domain(domain: &str) -> bool {
    let d = domain.trim_start_matches('.');
    [
        "youtube.com",
        "google.com",
        "googleusercontent.com",
        "youtube-nocookie.com",
    ]
    .iter()
    .any(|w| d == *w || d.ends_with(&format!(".{}", w)))
}

/// The cookies.txt for the cookies that matter to YouTube, or None when the sign-in cookies are not there yet
fn cookies_txt(cookies: &[Value]) -> Option<String> {
    let mine: Vec<&Value> = cookies
        .iter()
        .filter(|c| c["domain"].as_str().is_some_and(wanted_domain))
        .collect();
    if !mine.iter().any(|c| {
        c["name"]
            .as_str()
            .is_some_and(|n| SIGN_IN_COOKIES.contains(&n))
    }) {
        return None;
    }
    let mut out = String::from(
        "# Netscape HTTP Cookie File\n# Written by Sing-Along Studio after a sign-in to YouTube\n",
    );
    for line in mine.into_iter().filter_map(netscape_line) {
        out.push_str(&line);
        out.push('\n');
    }
    Some(out)
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// One DevTools command and its answer
async fn call(ws: &mut Socket, id: u64, method: &str) -> Result<Value, String> {
    ws.send(Message::text(
        json!({ "id": id, "method": method }).to_string(),
    ))
    .await
    .map_err(|e| e.to_string())?;
    while let Some(msg) = ws.next().await {
        if let Message::Text(text) = msg.map_err(|e| e.to_string())? {
            let v: Value = serde_json::from_str(text.as_str()).map_err(|e| e.to_string())?;
            if v["id"].as_u64() == Some(id) {
                return match v.get("error") {
                    Some(e) => Err(e.to_string()),
                    None => Ok(v["result"].clone()),
                };
            }
        }
    }
    Err("Chrome closed".into())
}

/// Waits for Chrome to write the port it listens on (we asked for port 0)
async fn devtools_url(profile: &Path, child: &mut tokio::process::Child) -> Result<String, String> {
    let file = profile.join("DevToolsActivePort");
    for _ in 0..100 {
        if let Ok(text) = std::fs::read_to_string(&file) {
            let mut lines = text.lines();
            if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
                return Ok(format!("ws://127.0.0.1:{}{}", port.trim(), path.trim()));
            }
        }
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            return Err("הדפדפן נסגר".into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Err("הדפדפן לא הגיב".into())
}

/// Starts the browser on the sign-in profile. `debug` = headless with the DevTools port open (Google refuses a sign-in in
/// such a browser, so the user never signs in there); otherwise an ordinary window.
fn spawn_browser(
    browser: &Path,
    profile: &Path,
    debug: bool,
) -> Result<tokio::process::Child, String> {
    let mut cmd = tokio::process::Command::new(browser);
    cmd.arg(format!("--user-data-dir={}", profile.display()))
        .args(["--no-first-run", "--no-default-browser-check"]);
    if debug {
        cmd.args(["--headless=new", "--remote-debugging-port=0", "about:blank"]);
    } else {
        cmd.arg("--window-size=520,760").arg(START_URL);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    cmd.spawn()
        .map_err(|e| format!("לא ניתן להפעיל את הדפדפן: {}", e))
}

/// Two steps, because Google refuses to sign in a browser that is being controlled: (1) a plain Chrome window on the
/// profile, which the user signs in to and closes; (2) the same profile opened headless with the DevTools port, only to
/// read the cookies it kept.
async fn sign_in(browser: &Path, out_file: &Path) -> Result<(), String> {
    let profile = paths().home.join("chrome-login");
    std::fs::create_dir_all(&profile).map_err(|e| e.to_string())?;

    let mut window = spawn_browser(browser, &profile, false)?;
    match tokio::time::timeout(LOGIN_TIMEOUT, window.wait()).await {
        Ok(_) => {}
        Err(_) => {
            let _ = window.kill().await;
            return Err("החלון נשאר פתוח יותר מדי זמן".to_string());
        }
    }
    // Chrome's own processes may still be shutting down and holding the profile
    tokio::time::sleep(Duration::from_secs(2)).await;

    let _ = std::fs::remove_file(profile.join("DevToolsActivePort"));
    let mut reader = spawn_browser(browser, &profile, true)?;
    let result = async {
        let url = devtools_url(&profile, &mut reader).await?;
        let (mut ws, _) = tokio_tungstenite::connect_async(url)
            .await
            .map_err(|e| e.to_string())?;
        let cookies = call(&mut ws, 1, "Storage.getCookies").await?["cookies"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let _ = call(&mut ws, 2, "Browser.close").await;
        let text = cookies_txt(&cookies)
            .ok_or("לא נמצאו עוגיות התחברות ליוטיוב (האם ההתחברות הושלמה לפני סגירת החלון?)")?;
        std::fs::write(out_file, text).map_err(|e| e.to_string())
    }
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(5), reader.wait()).await;
    result
}

async fn capture_cookies_impl(out_file: &Path, respect_cooldown: bool) -> Result<PathBuf, String> {
    let mut last_failure = LOCK.lock().await;
    if respect_cooldown {
        if let Some(at) = *last_failure {
            if at.elapsed() < RETRY_AFTER_FAILURE {
                return Err("ההתחברות ליוטיוב לא הושלמה לאחרונה".into());
            }
        }
    }
    let Some(browser) = find_browser() else {
        *last_failure = Some(Instant::now());
        return Err("לא נמצא Chrome או Edge (אפשר לקבוע את הנתיב ב-CHROME_PATH)".into());
    };
    log::info(&format!(
        "YouTube wants a sign-in: opening {} for the user to sign in",
        browser.display()
    ));
    match sign_in(&browser, out_file).await {
        Ok(()) => {
            *last_failure = None;
            log::info(&format!("YouTube cookies saved to {}", out_file.display()));
            Ok(out_file.to_path_buf())
        }
        Err(e) => {
            log::warn(&format!("signing in to YouTube failed: {}", e));
            *last_failure = Some(Instant::now());
            Err(e)
        }
    }
}

/// Opens Chrome for the user to sign in to YouTube and saves the cookies to `out_file`. Only one window at a time (other
/// callers wait for it), and none for a while after a failure. Returns the cookie file.
pub async fn capture_cookies(out_file: &Path) -> Result<PathBuf, String> {
    capture_cookies_impl(out_file, true).await
}

/// Explicitly triggered by the user (e.g., from the Phase 2 batch bot-check pause banner): opens Chrome right away
/// without waiting for the automatic retry cooldown.
pub async fn capture_cookies_interactive(out_file: &Path) -> Result<PathBuf, String> {
    capture_cookies_impl(out_file, false).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookie(domain: &str, name: &str) -> Value {
        json!({"domain": domain, "name": name, "value": "v", "path": "/", "secure": true, "expires": 1900000000.5})
    }

    #[test]
    fn cookies_txt_needs_the_sign_in_cookies() {
        assert!(cookies_txt(&[
            cookie(".youtube.com", "VISITOR_INFO1_LIVE"),
            cookie(".google.com", "NID")
        ])
        .is_none());
        // Cookies of other sites are not kept
        let text = cookies_txt(&[
            cookie(".google.com", "SAPISID"),
            cookie(".youtube.com", "PREF"),
            cookie(".example.com", "x"),
        ])
        .unwrap();
        assert!(text.starts_with("# Netscape HTTP Cookie File"));
        assert!(text.contains(".google.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tv\n"));
        assert!(text.contains("PREF") && !text.contains("example.com"));
    }

    #[test]
    fn domains() {
        assert!(
            wanted_domain(".youtube.com")
                && wanted_domain("accounts.google.com")
                && wanted_domain("www.youtube.com")
        );
        assert!(!wanted_domain("notyoutube.com") && !wanted_domain(".evilgoogle.com"));
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// Opens a real browser window and waits for a sign-in (up to 5 minutes):
    /// `cargo test --profile fast --lib chrome_login::live -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn sign_in_for_real() {
        let home = tempfile::tempdir().unwrap();
        crate::config::init(home.path().to_path_buf());
        let out = home.path().join("cookies.txt");
        let result = capture_cookies(&out).await;
        println!("{:?}", result);
        if result.is_ok() {
            println!("{}", std::fs::read_to_string(&out).unwrap().lines().count());
        }
    }
}
