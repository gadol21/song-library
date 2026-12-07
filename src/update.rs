//! Self-update of the desktop exe.
//!
//! The newest build is published (by .github/workflows/publish.yml) as one object in an Oracle Cloud bucket, reached
//! through a read-only pre-authenticated URL. At startup the desktop app sends a HEAD request for it: the object store
//! answers with `Content-MD5` (the MD5 of the whole file), which is compared with the MD5 of the running exe, so
//! nothing is downloaded to find out. When they differ the page shows a dialog; if the user agrees, the new file is
//! downloaded next to the exe as `<exe>.new` (checked against the MD5 the server gave), then
//!   `<exe>` -> `<exe>.old`, `<exe>.new` -> `<exe>`
//! (Windows allows renaming a running exe, not deleting it), and the new exe is started. The new process waits for the
//! old one to end and deletes `<exe>.old` (`finish_previous_update`).
//!
//! MD5 only tells "same file or not", which is all that is needed; the download is over HTTPS from our own bucket.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use md5::{Digest, Md5};
use serde_json::{json, Value};

use crate::{log, telemetry};

/// Wall-clock time with milliseconds, for the update's log lines: the old and the new process each write theirs to
/// app.log, so the lines show where the time between "install" and the new window goes.
fn stamp() -> String {
    chrono::Local::now().format("%H:%M:%S%.3f").to_string()
}

/// Read-only pre-authenticated URL of the published exe. `UPDATE_URL` (environment or .env) replaces it, for tests.
pub const UPDATE_URL: &str = "https://objectstorage.il-jerusalem-1.oraclecloud.com/p/8SjpORN4JGvUT7Po6qIJirt38qU0rz3Z8fjWBIEnMyTw_Wl-90Vj9yA7n52MjkHV/n/axowlmdiyxdv/b/sing-along-studio/o/SingAlongStudio.exe";

/// Set (to anything but empty or 0) to skip the check.
const DISABLE_VAR: &str = "SINGALONG_NO_UPDATE_CHECK";
/// Passed to the new process: the id of the old one, which it waits for before it opens its window.
const PREVIOUS_PID_VAR: &str = "SINGALONG_UPDATED_FROM_PID";
/// Passed to the new process: git SHA of the exe that triggered the self-update.
const PREVIOUS_SHA_VAR: &str = "SINGALONG_UPDATED_FROM_SHA";
static UPDATED_FROM_SHA: OnceLock<Option<String>> = OnceLock::new();

/// Git SHA of the previous build if this process was just launched by a self-update.
pub fn updated_from_sha() -> Option<String> {
    UPDATED_FROM_SHA.get().and_then(|v| v.clone())
}

#[derive(Clone, Debug)]
struct Remote {
    /// Base64 of the MD5, as in the Content-MD5 header
    md5: String,
    size: u64,
    /// Last-Modified header as the server wrote it
    published: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// No check ran (not the desktop app, a developer's build, or switched off)
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    Installing,
}

struct State {
    phase: Phase,
    remote: Option<Remote>,
    done: u64,
    /// The message of the last failed install (the dialog stays open and offers it again)
    error: Option<String>,
}

static STATE: Mutex<State> = Mutex::new(State {
    phase: Phase::Idle,
    remote: None,
    done: 0,
    error: None,
});
static INSTALLING: AtomicBool = AtomicBool::new(false);

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn update_url() -> String {
    std::env::var("UPDATE_URL")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| UPDATE_URL.to_string())
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(format!("sing-along-studio/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(20))
        .build()
        .expect("HTTP client")
}

/// The running exe, looked up once: after the file is renamed the system may report the new name.
fn exe_path() -> Option<PathBuf> {
    static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();
    EXE.get_or_init(|| std::env::current_exe().ok()).clone()
}

/// `<exe>.old` / `<exe>.new`: the extension is appended to the whole file name.
fn sibling(exe: &Path, suffix: &str) -> PathBuf {
    let mut name: OsString = exe.as_os_str().to_owned();
    name.push(".");
    name.push(suffix);
    PathBuf::from(name)
}

/// Why this process should not update itself, if so: a build run out of cargo's target folder (a developer's) or the
/// switch in the environment.
fn skip_reason(exe: &Path) -> Option<&'static str> {
    if let Ok(v) = std::env::var(DISABLE_VAR) {
        if !matches!(v.trim(), "" | "0") {
            return Some("switched off by the environment");
        }
    }
    if exe.components().any(|c| c.as_os_str() == "target") {
        return Some("running from a cargo target folder");
    }
    None
}

fn file_md5(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Md5::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(hasher.finalize()))
}

/// Ask the object store about the published file, without downloading it.
async fn fetch_remote(http: &reqwest::Client, url: &str) -> Result<Remote, String> {
    let resp = http
        .head(url)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let headers = resp.headers();
    let text = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().to_string())
    };
    let md5 = text("content-md5")
        .filter(|v| !v.is_empty())
        .ok_or("the server gave no Content-MD5")?;
    let size = text("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    Ok(Remote {
        md5,
        size,
        published: text("last-modified"),
    })
}

/// The published file when it differs from the running exe, None when they are the same. Sizes are compared first:
/// different sizes are different files, and the exe is hashed only when they match.
async fn check_once(exe: &Path, url: &str) -> Result<Option<Remote>, String> {
    let remote = fetch_remote(&http_client(), url).await?;
    let exe = exe.to_path_buf();
    let local_size = std::fs::metadata(&exe).map_err(|e| e.to_string())?.len();
    if remote.size != 0 && remote.size != local_size {
        return Ok(Some(remote));
    }
    let local = tokio::task::spawn_blocking(move || file_md5(&exe))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    Ok((local != remote.md5).then_some(remote))
}

/// Run once at startup, in the background. A failed check (offline, the file missing) is only logged.
pub async fn check_at_startup() {
    let Some(exe) = exe_path() else { return };
    if let Some(reason) = skip_reason(&exe) {
        log::info(&format!("Update check skipped: {}", reason));
        return;
    }
    state().phase = Phase::Checking;
    let started = Instant::now();
    match check_once(&exe, &update_url()).await {
        Ok(Some(remote)) => {
            log::info(&format!(
                "A new version is available ({} bytes, {})",
                remote.size,
                remote.published.as_deref().unwrap_or("?")
            ));
            telemetry::record_app_update(&telemetry::AppUpdateReport {
                action: "check",
                status: "available",
                latency_ms: Some(started.elapsed().as_millis() as u64),
                output_bytes: Some(remote.size),
                ..Default::default()
            });
            let mut s = state();
            s.remote = Some(remote);
            s.phase = Phase::Available;
        }
        Ok(None) => {
            log::info("This is the newest version");
            telemetry::record_app_update(&telemetry::AppUpdateReport {
                action: "check",
                status: "up_to_date",
                latency_ms: Some(started.elapsed().as_millis() as u64),
                ..Default::default()
            });
            state().phase = Phase::UpToDate;
        }
        Err(e) => {
            log::warn(&format!("Update check failed: {}", e));
            telemetry::record_app_update(&telemetry::AppUpdateReport {
                action: "check",
                status: "error",
                latency_ms: Some(started.elapsed().as_millis() as u64),
                error_message: Some(e),
                ..Default::default()
            });
            state().phase = Phase::UpToDate;
        }
    }
}

pub fn status_json() -> Value {
    let s = state();
    let name = match s.phase {
        Phase::Idle => "idle",
        Phase::Checking => "checking",
        Phase::UpToDate => "none",
        Phase::Available => "available",
        Phase::Downloading => "downloading",
        Phase::Installing => "installing",
    };
    json!({
        "state": name,
        "size": s.remote.as_ref().map(|r| r.size),
        "published": s.remote.as_ref().and_then(|r| r.published.clone()),
        "done": s.done,
        "error": s.error,
    })
}

/// Download `url` into `target`, checking size and MD5 against what the server says about the file it sends.
/// `progress` is told the bytes received so far.
async fn download_to(
    http: &reqwest::Client,
    url: &str,
    target: &Path,
    progress: impl Fn(u64),
) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    let mut resp = http
        .get(url)
        .timeout(Duration::from_secs(30 * 60))
        .send()
        .await
        .map_err(|e| format!("ההורדה נכשלה: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("ההורדה נכשלה: HTTP {}", resp.status()));
    }
    let expected_md5 = resp
        .headers()
        .get("content-md5")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_string());
    let expected_len: Option<u64> = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let mut file = tokio::fs::File::create(target)
        .await
        .map_err(|e| format!("אי אפשר לכתוב את {}: {}", target.display(), e))?;
    let mut hasher = Md5::new();
    let mut done = 0u64;
    let mut first = true;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("ההורדה נכשלה: {}", e))?
    {
        if first {
            // A real build is a Windows program: refuse an error page or anything else that is not one
            if cfg!(windows) && !chunk.starts_with(b"MZ") {
                return Err("הקובץ שהורד אינו תוכנה".into());
            }
            first = false;
        }
        hasher.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("אי אפשר לכתוב את {}: {}", target.display(), e))?;
        done += chunk.len() as u64;
        progress(done);
    }
    file.flush().await.map_err(|e| e.to_string())?;
    drop(file);
    if expected_len.is_some_and(|len| len != done) {
        return Err("ההורדה נקטעה".into());
    }
    let got = base64::engine::general_purpose::STANDARD.encode(hasher.finalize());
    match expected_md5 {
        Some(expected) if expected != got => Err("הקובץ שהורד פגום (סכום הביקורת שונה)".into()),
        Some(_) => Ok(()),
        None => Err("השרת לא סיפק סכום ביקורת לקובץ".into()),
    }
}

/// `<exe>` -> `<exe>.old`, `<new>` -> `<exe>`. When the second step fails the first is undone.
fn swap(exe: &Path, new: &Path) -> Result<(), String> {
    let old = sibling(exe, "old");
    let denied = |e: std::io::Error| {
        format!(
            "אי אפשר להחליף את התוכנה בתיקייה {}: {}",
            exe.parent().unwrap_or(exe).display(),
            e
        )
    };
    if old.exists() {
        std::fs::remove_file(&old).map_err(denied)?;
    }
    std::fs::rename(exe, &old).map_err(denied)?;
    if let Err(e) = std::fs::rename(new, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(denied(e));
    }
    Ok(())
}

/// Start the new exe with the same arguments and end this process.
fn relaunch(exe: &Path) -> Result<(), String> {
    let mut command = std::process::Command::new(exe);
    command
        .args(std::env::args_os().skip(1))
        .env(PREVIOUS_PID_VAR, std::process::id().to_string())
        .env(PREVIOUS_SHA_VAR, telemetry::git_sha());
    command
        .spawn()
        .map_err(|e| format!("אי אפשר להפעיל את הגרסה החדשה: {}", e))?;
    Ok(())
}

async fn install() {
    let Some(exe) = exe_path() else { return };
    let new = sibling(&exe, "new");
    let started = Instant::now();
    let expected_bytes = state().remote.as_ref().map(|r| r.size);
    let result = async {
        let http = http_client();
        let url = update_url();
        log::info(&format!("[update {}] Downloading", stamp()));
        download_to(&http, &url, &new, |done| state().done = done).await?;
        log::info(&format!(
            "[update {}] Downloaded; swapping the files",
            stamp()
        ));
        state().phase = Phase::Installing;
        swap(&exe, &new)?;
        log::info(&format!(
            "[update {}] The new version is in place; starting it",
            stamp()
        ));
        relaunch(&exe).inspect_err(|_| {
            // Put the old one back rather than leave an app that was replaced and does not start
            let old = sibling(&exe, "old");
            let _ = std::fs::rename(&exe, sibling(&exe, "failed"));
            let _ = std::fs::rename(&old, &exe);
            let _ = std::fs::remove_file(sibling(&exe, "failed"));
        })
    }
    .await;
    let latency_ms = started.elapsed().as_millis() as u64;
    match result {
        Ok(()) => {
            telemetry::record_app_update(&telemetry::AppUpdateReport {
                action: "install",
                status: "ok",
                latency_ms: Some(latency_ms),
                output_bytes: expected_bytes,
                ..Default::default()
            });
            log::info(&format!(
                "[update {}] The new process is started; this one exits",
                stamp()
            ));
            std::process::exit(0);
        }
        Err(e) => {
            log::error(&format!("Update failed: {}", e));
            telemetry::record_app_update(&telemetry::AppUpdateReport {
                action: "install",
                status: "error",
                latency_ms: Some(latency_ms),
                output_bytes: expected_bytes,
                error_message: Some(e.clone()),
                ..Default::default()
            });
            let _ = std::fs::remove_file(&new);
            let mut s = state();
            s.phase = Phase::Available;
            s.error = Some(e);
            INSTALLING.store(false, Ordering::SeqCst);
        }
    }
}

/// Start the download and install (the page follows it through `status_json`). Does nothing unless an update is waiting.
pub fn start_install() {
    {
        let mut s = state();
        if s.phase != Phase::Available || INSTALLING.swap(true, Ordering::SeqCst) {
            return;
        }
        s.phase = Phase::Downloading;
        s.done = 0;
        s.error = None;
    }
    tokio::spawn(install());
}

/// The routes the desktop window's page uses (merged into the app by `desktop.rs`).
pub fn routes() -> Router {
    Router::new()
        .route(
            "/__desktop/update/status",
            get(|| async { Json(status_json()) }),
        )
        .route(
            "/__desktop/update/install",
            post(|| async {
                start_install();
                Json(status_json())
            }),
        )
}

/// Call first thing at startup. After an update: wait for the previous process (it started this one and is leaving).
/// Then remove what an update leaves behind, `<exe>.old` and a half-downloaded `<exe>.new`, in the background: the old
/// exe can stay locked for a moment.
/// Returns true when this process was started by an update (its window should come to the front).
pub fn finish_previous_update() -> bool {
    log::info(&format!(
        "[update {}] Process {} started",
        stamp(),
        std::process::id()
    ));
    let from_sha = std::env::var(PREVIOUS_SHA_VAR)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    std::env::remove_var(PREVIOUS_SHA_VAR);
    let _ = UPDATED_FROM_SHA.set(from_sha);
    let updated = if let Some(pid) = std::env::var(PREVIOUS_PID_VAR)
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
    {
        std::env::remove_var(PREVIOUS_PID_VAR);
        log::info(&format!(
            "[update {}] Waiting for the previous process {} to end",
            stamp(),
            pid
        ));
        wait_for_process(pid, 15_000);
        log::info(&format!(
            "[update {}] The previous process has ended",
            stamp()
        ));
        true
    } else {
        false
    };
    let Some(exe) = exe_path() else {
        return updated;
    };
    std::thread::spawn(move || {
        for attempt in 0..20 {
            if remove_leftovers(&exe) {
                log::info(&format!(
                    "[update {}] The previous version's leftover files are removed",
                    stamp()
                ));
                return;
            }
            std::thread::sleep(Duration::from_millis(if attempt < 5 { 200 } else { 1000 }));
        }
        log::warn("Could not remove the previous version's leftover files");
    });
    updated
}

/// Delete `<exe>.old` and `<exe>.new`. True when neither is left.
fn remove_leftovers(exe: &Path) -> bool {
    let mut clean = true;
    for suffix in ["old", "new"] {
        let path = sibling(exe, suffix);
        if path.exists() && std::fs::remove_file(&path).is_err() {
            clean = false;
        }
    }
    clean
}

#[cfg(windows)]
fn wait_for_process(pid: u32, max_ms: u32) {
    extern "system" {
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> isize;
        fn WaitForSingleObject(handle: isize, milliseconds: u32) -> u32;
        fn CloseHandle(handle: isize) -> i32;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    unsafe {
        let handle = OpenProcess(SYNCHRONIZE, 0, pid);
        if handle != 0 {
            WaitForSingleObject(handle, max_ms);
            CloseHandle(handle);
        }
    }
}

#[cfg(not(windows))]
fn wait_for_process(_pid: u32, _max_ms: u32) {}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{header, HeaderMap, HeaderValue};

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("singalong-update-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn md5_b64(data: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(Md5::digest(data))
    }

    /// A stand-in for the bucket: GET and HEAD of /exe answer with the bytes and a Content-MD5.
    async fn stand_in(body: &'static [u8], md5: String) -> String {
        let app = Router::new().route(
            "/exe",
            get(move || {
                let md5 = md5.clone();
                async move {
                    let mut h = HeaderMap::new();
                    h.insert("content-md5", HeaderValue::from_str(&md5).unwrap());
                    h.insert(
                        header::LAST_MODIFIED,
                        HeaderValue::from_static("Sat, 17 Oct 2026 08:22:18 GMT"),
                    );
                    (h, body)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://127.0.0.1:{}/exe", port)
    }

    #[test]
    fn leftovers_are_named_after_the_whole_file_name() {
        assert_eq!(
            sibling(Path::new("C:/apps/SingAlongStudio.exe"), "new"),
            PathBuf::from("C:/apps/SingAlongStudio.exe.new")
        );
        assert_eq!(sibling(Path::new("a/b"), "old"), PathBuf::from("a/b.old"));
    }

    #[test]
    fn developer_builds_do_not_update() {
        assert!(skip_reason(Path::new(
            "/src/song-library/target/release/SingAlongStudio.exe"
        ))
        .is_some());
        assert!(skip_reason(Path::new("/apps/SingAlongStudio.exe")).is_none());
    }

    #[test]
    fn md5_of_a_file_matches_the_header_format() {
        let dir = scratch("md5");
        let file = dir.join("f");
        std::fs::write(&file, b"hello").unwrap();
        // md5("hello") = 5d41402abc4b2a76b9719d911017c592
        assert_eq!(file_md5(&file).unwrap(), "XUFAKrxLKna5cZ2REBfFkg==");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn swap_replaces_the_exe_and_keeps_the_old_one_aside() {
        let dir = scratch("swap");
        let exe = dir.join("App.exe");
        std::fs::write(&exe, b"old build").unwrap();
        std::fs::write(sibling(&exe, "old"), b"older leftover").unwrap();
        let new = sibling(&exe, "new");
        std::fs::write(&new, b"new build").unwrap();
        swap(&exe, &new).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new build");
        assert_eq!(std::fs::read(sibling(&exe, "old")).unwrap(), b"old build");
        assert!(!new.exists());
        // What the new process does at start
        assert!(remove_leftovers(&exe));
        assert!(!sibling(&exe, "old").exists());
        assert_eq!(std::fs::read(&exe).unwrap(), b"new build");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_swap_leaves_the_exe_in_place() {
        let dir = scratch("swapfail");
        let exe = dir.join("App.exe");
        std::fs::write(&exe, b"old build").unwrap();
        // The new file does not exist, so the second rename fails
        assert!(swap(&exe, &sibling(&exe, "new")).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old build");
        assert!(!sibling(&exe, "old").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn check_compares_the_remote_md5_with_the_exe() {
        const BODY: &[u8] = b"the published build";
        let url = stand_in(BODY, md5_b64(BODY)).await;
        let dir = scratch("check");
        let exe = dir.join("App.exe");

        std::fs::write(&exe, b"an older build").unwrap();
        let remote = check_once(&exe, &url).await.unwrap().expect("an update");
        assert_eq!(remote.md5, md5_b64(BODY));
        assert_eq!(remote.size, BODY.len() as u64);
        assert_eq!(
            remote.published.as_deref(),
            Some("Sat, 17 Oct 2026 08:22:18 GMT")
        );

        // Same size, different bytes: only the hash can tell
        std::fs::write(&exe, b"THE PUBLISHED BUILD").unwrap();
        assert!(check_once(&exe, &url).await.unwrap().is_some());

        std::fs::write(&exe, BODY).unwrap();
        assert!(check_once(&exe, &url).await.unwrap().is_none());
        assert!(check_once(&exe, &url.replace("/exe", "/missing"))
            .await
            .is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn download_verifies_the_checksum() {
        // Starts with "MZ" like a real Windows program, which the download checks for on Windows
        const BODY: &[u8] = b"MZ the published build";
        let dir = scratch("download");
        let target = dir.join("App.exe.new");
        let http = http_client();

        let good = stand_in(BODY, md5_b64(BODY)).await;
        let seen = std::sync::atomic::AtomicU64::new(0);
        download_to(&http, &good, &target, |done| {
            seen.store(done, Ordering::SeqCst)
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), BODY);
        assert_eq!(seen.load(Ordering::SeqCst), BODY.len() as u64);

        let bad = stand_in(BODY, md5_b64(b"something else")).await;
        let err = download_to(&http, &bad, &target, |_| {}).await.unwrap_err();
        assert!(err.contains("פגום"), "{}", err);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_download_that_is_not_a_program_is_refused_on_windows() {
        const PAGE: &[u8] = b"<html>Not found</html>";
        let dir = scratch("notexe");
        let target = dir.join("App.exe.new");
        let url = stand_in(PAGE, md5_b64(PAGE)).await;
        let result = download_to(&http_client(), &url, &target, |_| {}).await;
        // Elsewhere there is no such check (the test files are not programs)
        assert_eq!(result.is_err(), cfg!(windows), "{:?}", result);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
