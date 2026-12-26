//! Audio and video from YouTube links, through yt-dlp.
//!
//! yt-dlp and a small JavaScript runtime it needs for YouTube (QuickJS-ng) are downloaded the first time a link is
//! used, into <home>/bin, and verified against known checksums. yt-dlp keeps itself current (`yt-dlp -U`): once a
//! week, and right away when YouTube refuses a download. There is no FFmpeg: yt-dlp downloads the streams as they
//! are and this app converts the audio to MP3 and joins a video's separate video and audio streams itself.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::config::paths;
use crate::log;

/// Songs are never this long; the cap also stops accidental livestream/hour-long mix downloads
pub const MAX_DURATION_SECONDS: u64 = 20 * 60;

/// YouTube serves audio through several "clients", and yt-dlp picks them per request. Some of them hand out stream
/// URLs that are refused with HTTP 403, so a failed download is retried through these alternatives (None = yt-dlp's
/// own choice).
const PLAYER_CLIENT_ATTEMPTS: [Option<&str>; 3] = [None, Some("default,-android_vr"), Some("mweb")];

/// Tries for one yt-dlp search (waiting 4 s, then 8 s, between them)
const SEARCH_ATTEMPTS: u32 = 3;

/// Errors worth retrying with another client; anything else (private/removed video...) fails right away
const RETRYABLE: [&str; 4] = [
    "403",
    "forbidden",
    "requested format is not available",
    "page needs to be reloaded",
];

/// Small video with its audio track: Gemini counts video tokens per second regardless of resolution,
/// so a low resolution only saves download/upload time. Prefer MP4 (H.264 + AAC), which Gemini accepts.
/// A karaoke video to keep as it is: H.264 up to full HD with AAC audio (the only codecs the exports can read), preferably
/// one file, else a video-only and an audio-only stream that `mp4::merge_streams` joins.
const VIDEO_FORMAT: &str = "bv*[height<=1080][vcodec^=avc1]+ba[ext=m4a]/b[height<=1080][vcodec^=avc1][ext=mp4]/bv*[height<=1080][ext=mp4]+ba[ext=m4a]/b[ext=mp4]";

/// Audio: YouTube's AAC stream when it has one (converted to MP3 here; Opus would need a decoder this app lacks)
const AUDIO_FORMAT: &str = "bestaudio[ext=m4a]/bestaudio[ext=mp4]/bestaudio/best";

/// yt-dlp updates itself at most this often (plus whenever YouTube refuses a download)
const UPDATE_INTERVAL: Duration = Duration::from_secs(7 * 24 * 3600);

#[derive(Debug)]
pub struct AudioDownloadError(pub String);

pub struct MediaInfo {
    pub title: String,
    pub artist: String,
    pub duration: f64,
}

// ---------------------------------------------------------------- the helper programs

struct Tool {
    file: &'static str,
    url: &'static str,
    /// Pinned SHA-256, or None to check against yt-dlp's published SHA2-256SUMS
    sha256: Option<&'static str>,
}

#[cfg(windows)]
const TOOLS: [Tool; 2] = [
    Tool {
        file: "yt-dlp.exe",
        url: "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe",
        sha256: None,
    },
    Tool {
        file: "qjs.exe",
        url:
            "https://github.com/quickjs-ng/quickjs/releases/download/v0.17.0/qjs-windows-x86_64.exe",
        sha256: Some("2aeabf0092c3262d6b2609824418f7dd7ed1f1df939f73b2b15645230cac0d77"),
    },
];
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const TOOLS: [Tool; 2] = [
    Tool {
        file: "yt-dlp",
        url: "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux",
        sha256: None,
    },
    Tool {
        file: "qjs",
        url: "https://github.com/quickjs-ng/quickjs/releases/download/v0.17.0/qjs-linux-x86_64",
        sha256: Some("0bfc02511a9f549c28b53880d988fc7cd5d361e90c5e8afdfcd7dc6774ceace5"),
    },
];
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const TOOLS: [Tool; 2] = [
    Tool {
        file: "yt-dlp",
        url: "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux_aarch64",
        sha256: None,
    },
    Tool {
        file: "qjs",
        url: "https://github.com/quickjs-ng/quickjs/releases/download/v0.17.0/qjs-linux-aarch64",
        sha256: Some("3372133484edf50a69f3c67903af41206d22a061e930e3cfb63269272ef56d2e"),
    },
];
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const TOOLS: [Tool; 2] = [
    Tool {
        file: "yt-dlp",
        url: "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_macos",
        sha256: None,
    },
    Tool {
        file: "qjs",
        url: "https://github.com/quickjs-ng/quickjs/releases/download/v0.17.0/qjs-darwin-arm64",
        sha256: Some("8be3ddfe3397d2e692e4e1e8972ee9d032a0a580505d2f8b4ea528cf1b651c11"),
    },
];
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
const TOOLS: [Tool; 2] = [
    Tool {
        file: "yt-dlp",
        url: "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_macos",
        sha256: None,
    },
    Tool {
        file: "qjs",
        url: "https://github.com/quickjs-ng/quickjs/releases/download/v0.17.0/qjs-darwin-x86_64",
        sha256: Some("9e5e101b4fd13cda3204222ca9f8be35412c41dcdef3745829633b7a67245412"),
    },
];

const YTDLP_SUMS_URL: &str =
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/SHA2-256SUMS";

/// One download of the tools at a time, shared by all requests
static TOOLS_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(data)
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect()
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(format!("sing-along-studio/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(600))
        .build()
        .expect("HTTP client")
}

async fn download(http: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    let r = http.get(url).send().await.map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("HTTP {} for {}", r.status().as_u16(), url));
    }
    Ok(r.bytes().await.map_err(|e| e.to_string())?.to_vec())
}

/// Download one tool into bin/, verified, written under a temporary name and then renamed into place.
async fn install(http: &reqwest::Client, tool: &Tool, bin: &Path) -> Result<(), String> {
    log::info(&format!("Downloading {} from {}", tool.file, tool.url));
    let data = download(http, tool.url).await?;
    let expected = match tool.sha256 {
        Some(h) => h.to_string(),
        None => {
            let sums = String::from_utf8_lossy(&download(http, YTDLP_SUMS_URL).await?).into_owned();
            let asset = tool.url.rsplit('/').next().unwrap_or(tool.file);
            sums.lines()
                .find_map(|l| {
                    let mut it = l.split_whitespace();
                    let (hash, name) = (it.next()?, it.next()?);
                    (name.trim_start_matches('*') == asset).then(|| hash.to_lowercase())
                })
                .ok_or_else(|| format!("{} is not listed in yt-dlp's checksums", asset))?
        }
    };
    if sha256_hex(&data) != expected {
        return Err(format!("{}: checksum mismatch", tool.file));
    }
    let part = bin.join(format!("{}.part", tool.file));
    std::fs::write(&part, &data).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755));
    }
    std::fs::rename(&part, bin.join(tool.file)).map_err(|e| e.to_string())?;
    Ok(())
}

struct Tools {
    ytdlp: PathBuf,
    qjs: PathBuf,
}

fn command(program: &Path) -> tokio::process::Command {
    #[allow(unused_mut)]
    let mut cmd = tokio::process::Command::new(program);
    #[cfg(windows)]
    {
        // No console window flashing up from the desktop app
        cmd.creation_flags(0x0800_0000);
    }
    cmd.kill_on_drop(true);
    cmd
}

/// Let yt-dlp update itself; failures are only logged (the installed copy keeps working).
async fn self_update(ytdlp: &Path) {
    let stamp = ytdlp.with_extension("updated");
    match command(ytdlp).arg("-U").arg("--no-warnings").output().await {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stdout);
            log::info(&format!(
                "yt-dlp -U: {}",
                text.lines().last().unwrap_or("").trim()
            ));
        }
        Err(e) => log::warn(&format!("yt-dlp -U failed: {}", e)),
    }
    let _ = std::fs::write(stamp, b"");
}

/// The helper programs, downloading them the first time.
async fn ensure_tools() -> Result<Tools, AudioDownloadError> {
    let _guard = TOOLS_LOCK.lock().await;
    let bin = paths().bin.clone();
    std::fs::create_dir_all(&bin).map_err(|e| AudioDownloadError(e.to_string()))?;
    let http = http_client();
    for tool in &TOOLS {
        if !bin.join(tool.file).is_file() {
            let started = std::time::Instant::now();
            let res = install(&http, tool, &bin).await;
            let tool_name = if tool.file.starts_with("yt-dlp") {
                "yt-dlp"
            } else {
                "quickjs"
            };
            crate::telemetry::record_tool_bootstrap(&crate::telemetry::ToolBootstrapReport {
                tool: tool_name.into(),
                latency_ms: started.elapsed().as_millis() as u64,
                output_bytes: std::fs::metadata(bin.join(tool.file)).ok().map(|m| m.len()),
                error_message: res.as_ref().err().cloned(),
            });
            res.map_err(|e| AudioDownloadError(format!("הורדת רכיב ההורדה מיוטיוב נכשלה: {}", e)))?;
            if tool.file.starts_with("yt-dlp") {
                let _ = std::fs::write(bin.join(tool.file).with_extension("updated"), b"");
            }
        }
    }
    let ytdlp = bin.join(TOOLS[0].file);
    let stale = std::fs::metadata(ytdlp.with_extension("updated"))
        .and_then(|m| m.modified())
        .map(|t| t.elapsed().unwrap_or_default() > UPDATE_INTERVAL)
        .unwrap_or(true);
    if stale {
        self_update(&ytdlp).await;
    }
    Ok(Tools {
        ytdlp,
        qjs: bin.join(TOOLS[1].file),
    })
}

// ---------------------------------------------------------------- downloads

/// Return a clean http(s) link ("www.youtube.com/..." gets https://), or an error.
pub fn normalize_url(url: &str) -> Result<String, AudioDownloadError> {
    let mut url = crate::py::strip(url).to_string();
    if !url.is_empty() && !url.contains("://") {
        url = format!("https://{}", url); // allow pasting "www.youtube.com/watch?v=..."
    }
    let (scheme, rest) = url.split_once(':').unwrap_or(("", ""));
    let scheme_ok = matches!(scheme.to_lowercase().as_str(), "http" | "https");
    let netloc = rest
        .strip_prefix("//")
        .map(|r| r.split(['/', '?', '#']).next().unwrap_or(""))
        .unwrap_or("");
    if !scheme_ok || !netloc.contains('.') || url.chars().any(crate::py::is_space) {
        return Err(AudioDownloadError(
            "הקישור אינו תקין. הדבק כתובת מלאה שמתחילה ב-https://".into(),
        ));
    }
    Ok(url)
}

/// yt-dlp colors its messages for terminals and prefixes them with "ERROR: ".
fn clean_message(stderr: &str) -> String {
    let ansi = regex::Regex::new("\x1b\\[[0-9;]*m").unwrap();
    let text = ansi.replace_all(stderr, "");
    let errors: Vec<&str> = text.lines().filter(|l| l.starts_with("ERROR:")).collect();
    let chosen = if errors.is_empty() {
        text.trim().to_string()
    } else {
        errors.join("\n")
    };
    chosen.replace("ERROR: ", "").trim().to_string()
}

// ---------------------------------------------------------------- cookies, for YouTube's "sign in to confirm you're not a bot"

/// Where yt-dlp gets the user's YouTube cookies from when YouTube asks it to sign in. Cookies are never used unless
/// YouTube asks (they are the user's own account: yt-dlp warns that using it can get an account flagged).
#[derive(Clone, Debug, PartialEq)]
enum CookieSource {
    /// A cookies.txt (Netscape format) exported from a browser, kept in the settings folder
    File(PathBuf),
    /// A browser yt-dlp reads the cookies from by itself ("chrome", "firefox", "edge"...)
    Browser(String),
}

impl CookieSource {
    fn args(&self) -> Vec<String> {
        match self {
            CookieSource::File(path) => vec!["--cookies".into(), path.display().to_string()],
            CookieSource::Browser(name) => vec!["--cookies-from-browser".into(), name.clone()],
        }
    }

    fn describe(&self) -> String {
        match self {
            CookieSource::File(path) => format!("קובץ {}", path.display()),
            CookieSource::Browser(name) => name.clone(),
        }
    }

    fn telemetry_name(&self) -> String {
        match self {
            CookieSource::File(_) => "cookies_txt".into(),
            CookieSource::Browser(name) => name.clone(),
        }
    }
}

#[derive(Debug, Default, Clone)]
struct DownloadTrace {
    bot_check_hit: bool,
    cookie_source: Option<String>,
    retries: u32,
    ytdlp_updated: bool,
}

/// The source that worked last, tried first next time
static COOKIE_SOURCE: std::sync::Mutex<Option<CookieSource>> = std::sync::Mutex::new(None);

/// The browsers tried, in order, when `YTDLP_COOKIES_BROWSER` (a comma separated list) is not set. Chrome and Edge on
/// Windows keep their cookies in a form yt-dlp can't open since Chrome 127 ("app-bound encryption"), so they usually fail
/// and Firefox is what works, but they cost nothing to try.
const DEFAULT_COOKIE_BROWSERS: [&str; 3] = ["chrome", "firefox", "edge"];

/// The file the user can put in the settings folder
const COOKIES_FILE: &str = "cookies.txt";

fn cookie_sources() -> Vec<CookieSource> {
    let mut sources = Vec::new();
    let file = paths().home.join(COOKIES_FILE);
    if file.is_file() {
        sources.push(CookieSource::File(file));
    }
    let browsers = std::env::var("YTDLP_COOKIES_BROWSER")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let names: Vec<String> = match browsers {
        Some(list) => list
            .split(',')
            .map(|b| b.trim().to_lowercase())
            .filter(|b| !b.is_empty())
            .collect(),
        None => DEFAULT_COOKIE_BROWSERS
            .iter()
            .map(|b| b.to_string())
            .collect(),
    };
    sources.extend(names.into_iter().map(CookieSource::Browser));
    sources
}

/// yt-dlp's answer when YouTube takes it for a bot
fn is_bot_check(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("not a bot") || m.contains("sign in to confirm")
}

/// yt-dlp could not read the browser's cookies (browser missing, database locked, Chrome's encryption)
fn is_cookie_error(message: &str) -> bool {
    let m = message.to_lowercase();
    !is_bot_check(message)
        && (m.contains("cookie")
            || m.contains("dpapi")
            || m.contains("decrypt")
            || m.contains("keyring"))
}

/// Why `try_sources` gave up
#[derive(Debug, PartialEq)]
enum CookieFailure {
    /// A problem that has nothing to do with signing in: the answer as it is
    Other(String),
    /// YouTube wants a sign-in and none of the sources helped (what each one said)
    SignIn(Vec<String>),
}

/// The core of `with_cookies`: runs `attempt` (one yt-dlp run, given extra arguments) with the `remembered` source or none,
/// and when YouTube asks for a sign-in, with the other `sources` in turn. Returns the result with the source that made it
/// work, if one had to.
async fn try_sources<T, F, Fut>(
    remembered: Option<CookieSource>,
    sources: Vec<CookieSource>,
    attempt: F,
) -> Result<(T, Option<CookieSource>), CookieFailure>
where
    F: Fn(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    match attempt(
        remembered
            .as_ref()
            .map(CookieSource::args)
            .unwrap_or_default(),
    )
    .await
    {
        Ok(value) => return Ok((value, None)),
        Err(e) if is_bot_check(&e) => log::warn(&format!(
            "YouTube asked yt-dlp to sign in; trying cookies ({})",
            e.lines().next().unwrap_or("")
        )),
        Err(e) => return Err(CookieFailure::Other(e)),
    }
    let mut notes = Vec::new();
    for source in sources
        .into_iter()
        .filter(|s| Some(s) != remembered.as_ref())
    {
        match attempt(source.args()).await {
            Ok(value) => return Ok((value, Some(source))),
            Err(e) if is_bot_check(&e) => notes.push(format!(
                "{}: יוטיוב ביקש התחברות גם עם העוגיות האלה (אולי אינך מחובר ליוטיוב שם)",
                source.describe()
            )),
            Err(e) if is_cookie_error(&e) => {
                let first_line: String = e.lines().next().unwrap_or("").chars().take(120).collect();
                log::warn(&format!(
                    "yt-dlp could not use the cookies from {}: {}",
                    source.describe(),
                    first_line
                ));
                notes.push(format!(
                    "{}: לא ניתן לקרוא את העוגיות ({})",
                    source.describe(),
                    first_line
                ));
            }
            // Another problem (the video is gone...): that is the answer
            Err(e) => return Err(CookieFailure::Other(e)),
        }
    }
    Err(CookieFailure::SignIn(notes))
}

/// Runs a yt-dlp attempt without cookies, or with the source that worked before. If YouTube asks for a sign-in, the cookie
/// sources are tried one after the other and the one that works is remembered.
async fn with_cookies<T, F, Fut>(
    attempt: F,
    mut trace: Option<&mut DownloadTrace>,
) -> Result<T, String>
where
    F: Fn(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    let remembered = COOKIE_SOURCE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let initial_source = remembered
        .as_ref()
        .map(CookieSource::telemetry_name)
        .unwrap_or_else(|| "none".into());
    match try_sources(remembered, cookie_sources(), &attempt).await {
        Ok((value, worked)) => {
            if let Some(source) = worked {
                log::info(&format!(
                    "yt-dlp works with the cookies from {}",
                    source.describe()
                ));
                if let Some(tr) = trace {
                    tr.bot_check_hit = true;
                    tr.cookie_source = Some(source.telemetry_name());
                }
                *COOKIE_SOURCE.lock().unwrap_or_else(|e| e.into_inner()) = Some(source);
            } else if let Some(tr) = trace {
                tr.cookie_source = Some(initial_source);
            }
            Ok(value)
        }
        Err(CookieFailure::Other(e)) => {
            if let Some(tr) = trace {
                tr.cookie_source = Some(initial_source);
            }
            Err(e)
        }
        // Nothing found on this machine: let the user sign in to YouTube in a Chrome window and use what that gives.
        // During a Phase 2 batch run (`with_batch_download_guard`), flip the shared pause flag and return the
        // bot-check error immediately so waiting songs bail out without touching YouTube again and the batch
        // coordinator pauses once to let the user trigger `sign_in_interactive()` from the banner.
        Err(CookieFailure::SignIn(mut notes)) => {
            if let Some(tr) = trace.as_deref_mut() {
                tr.bot_check_hit = true;
            }
            if let Some(flag) = batch_pause_flag() {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                if let Some(tr) = trace {
                    tr.cookie_source = Some("deferred_batch_login".into());
                }
                return Err(sign_in_message(&notes));
            }
            let file = paths().home.join(COOKIES_FILE);
            match crate::chrome_login::capture_cookies(&file).await {
                Ok(file) => {
                    let source = CookieSource::File(file);
                    match attempt(source.args()).await {
                        Ok(value) => {
                            if let Some(tr) = trace {
                                tr.cookie_source = Some("chrome_login".into());
                            }
                            *COOKIE_SOURCE.lock().unwrap_or_else(|e| e.into_inner()) = Some(source);
                            Ok(value)
                        }
                        Err(e) if is_bot_check(&e) => {
                            if let Some(tr) = trace {
                                tr.cookie_source = Some("chrome_login_failed".into());
                            }
                            notes.push("יוטיוב ביקש התחברות גם אחרי ההתחברות בחלון Chrome".into());
                            Err(sign_in_message(&notes))
                        }
                        Err(e) => Err(e),
                    }
                }
                Err(e) => {
                    if let Some(tr) = trace {
                        tr.cookie_source = Some("none".into());
                    }
                    notes.push(format!("התחברות בחלון Chrome: {}", e));
                    Err(sign_in_message(&notes))
                }
            }
        }
    }
}

tokio::task_local! {
    static BATCH_DOWNLOAD_PAUSE_FLAG: std::sync::Arc<std::sync::atomic::AtomicBool>;
}

fn batch_pause_flag() -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> {
    BATCH_DOWNLOAD_PAUSE_FLAG.try_with(Clone::clone).ok()
}

fn batch_download_is_paused() -> bool {
    batch_pause_flag()
        .map(|f| f.load(std::sync::atomic::Ordering::SeqCst))
        .unwrap_or(false)
}

/// Runs `fut` inside a batch download guard: defers automatic Chrome sign-in popups and short-circuits
/// queued `yt-dlp` calls without hitting YouTube once any song in the batch triggers a bot check.
pub async fn with_batch_download_guard<F: std::future::Future>(
    bot_check_paused: std::sync::Arc<std::sync::atomic::AtomicBool>,
    fut: F,
) -> F::Output {
    BATCH_DOWNLOAD_PAUSE_FLAG.scope(bot_check_paused, fut).await
}

fn is_sign_in_message(message: &str) -> bool {
    message.starts_with("יוטיוב דורש התחברות")
}

/// True when an error string indicates YouTube requested a bot-check / sign-in verification.
pub fn is_bot_check_error(message: &str) -> bool {
    is_bot_check(message) || is_sign_in_message(message) || message.contains("יוטיוב דורש התחברות")
}

/// Opens the interactive YouTube Chrome sign-in window and remembers the resulting cookies for subsequent downloads.
pub async fn sign_in_interactive() -> Result<(), String> {
    let file = paths().home.join(COOKIES_FILE);
    let saved = crate::chrome_login::capture_cookies_interactive(&file).await?;
    *COOKIE_SOURCE.lock().unwrap_or_else(|e| e.into_inner()) = Some(CookieSource::File(saved));
    Ok(())
}

/// What to tell the user when YouTube wants a sign-in and no cookies could be found. The first line says it all (the CSV
/// import's list shows only that); the rest are the details.
fn sign_in_message(notes: &[String]) -> String {
    let mut message = format!(
        "יוטיוב דורש התחברות (בדיקת בוט). האפליקציה פותחת חלון Chrome להתחברות ליוטיוב (התחבר וסגור את החלון); אפשר גם להיכנס ליוטיוב ב-Firefox, או לשים קובץ {} בתיקייה {}.",
        COOKIES_FILE,
        paths().home.display()
    );
    for note in notes {
        message.push_str(&format!("\n• {}", note));
    }
    message.push_str("\nChrome ו-Edge בווינדוס חוסמים קריאה של העוגיות שלהם, ולכן Firefox הוא הדרך הפשוטה: האפליקציה תשתמש בעוגיות שלו אוטומטית. אפשר גם לייצא עוגיות מ-Chrome לקובץ cookies.txt (בתוסף כמו \"Get cookies.txt LOCALLY\", מחלון גלישה בסתר). שם הדפדפן אפשר לקבוע ב-YTDLP_COOKIES_BROWSER בקובץ .env.");
    message
}

/// One yt-dlp attempt writing out_dir/<basename>.<ext>; returns yt-dlp's info, or None if the video was filtered out.
async fn run_ytdlp(
    tools: &Tools,
    url: &str,
    out_dir: &Path,
    basename: &str,
    clients: Option<&str>,
    format: &str,
    extra: &[String],
) -> Result<Option<Value>, String> {
    let mut cmd = command(&tools.ytdlp);
    cmd.args(extra);
    cmd.arg("--no-js-runtimes")
        .arg("--js-runtimes")
        .arg(format!("quickjs:{}", tools.qjs.display()))
        // Never let a system FFmpeg take part: results must not depend on what else is installed
        .arg("--ffmpeg-location")
        .arg(out_dir.join("no-ffmpeg"))
        .args([
            "--no-playlist",
            "--no-warnings",
            "--no-progress",
            "--color",
            "never",
            "--no-mtime",
        ])
        .args([
            "--match-filter",
            &format!("duration <= {}", MAX_DURATION_SECONDS),
        ])
        .args(["-f", format])
        .arg("-o")
        .arg(out_dir.join(format!("{}.%(ext)s", basename)))
        .args(["--no-simulate", "--print", "after_move:%()j"]);
    if let Some(c) = clients {
        cmd.arg("--extractor-args")
            .arg(format!("youtube:player_client={}", c));
    }
    cmd.arg("--").arg(url);
    let out = cmd.output().await.map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(clean_message(&String::from_utf8_lossy(&out.stderr)));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let info = stdout.lines().rev().find_map(|l| {
        serde_json::from_str::<Value>(l.trim())
            .ok()
            .filter(Value::is_object)
    });
    Ok(info)
}

fn too_long_error() -> AudioDownloadError {
    AudioDownloadError(format!(
        "לא ניתן להוריד את הסרטון (ייתכן שהוא ארוך מ-{} דקות)",
        MAX_DURATION_SECONDS / 60
    ))
}

/// Maximum concurrent yt-dlp media downloads across the app (allows batch songs to overlap
/// without hammering YouTube and triggering bot checks).
const YTDLP_DOWNLOAD_CONCURRENCY: usize = 2;
/// Maximum concurrent lightweight yt-dlp searches (`--flat-playlist --dump-json`), decoupled
/// from downloads so searches never stall behind multi-second media downloads.
const YTDLP_SEARCH_CONCURRENCY: usize = 3;

static YTDLP_DOWNLOAD_GATE: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(YTDLP_DOWNLOAD_CONCURRENCY);
static YTDLP_SEARCH_GATE: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(YTDLP_SEARCH_CONCURRENCY);

/// Runs an async yt-dlp download while holding one download semaphore permit.
async fn with_ytdlp_download_slot<F, T>(fut: F) -> T
where
    F: std::future::Future<Output = T>,
{
    let _slot = YTDLP_DOWNLOAD_GATE
        .acquire()
        .await
        .expect("yt-dlp download semaphore is never closed");
    fut.await
}

/// Runs an async yt-dlp search while holding one search semaphore permit (decoupled from downloads).
async fn with_ytdlp_search_slot<F, T>(fut: F) -> T
where
    F: std::future::Future<Output = T>,
{
    let _slot = YTDLP_SEARCH_GATE
        .acquire()
        .await
        .expect("yt-dlp search semaphore is never closed");
    fut.await
}

/// True while at least one YouTube yt-dlp download is currently running.
pub fn is_download_busy() -> bool {
    YTDLP_DOWNLOAD_GATE.available_permits() < YTDLP_DOWNLOAD_CONCURRENCY
}

/// Run yt-dlp, retrying through other YouTube clients when a download is refused.
/// Bounded through `YTDLP_DOWNLOAD_GATE` so concurrent batch songs don't overwhelm YouTube.
/// Each attempt gets its own subfolder of work_dir. Returns (that folder, yt-dlp's info).
async fn download_with_retries(
    url: &str,
    work_dir: &Path,
    basename: &str,
    format: &str,
    trace: &mut DownloadTrace,
) -> Result<(PathBuf, Value), AudioDownloadError> {
    with_ytdlp_download_slot(async {
        if batch_download_is_paused() {
            return Err(AudioDownloadError(
                "יוטיוב דורש התחברות (ההכנה הושהתה)".into(),
            ));
        }
        let tools = ensure_tools().await?;
        let mut last_error = String::new();
        let mut updated = false;
        let mut attempt = 0u32;
        let mut clients_index = 0;
        while clients_index < PLAYER_CLIENT_ATTEMPTS.len() {
            let out_dir = work_dir.join(format!("attempt{}", attempt));
            if attempt > 0 {
                trace.retries = attempt;
            }
            attempt += 1;
            std::fs::create_dir_all(&out_dir).map_err(|e| AudioDownloadError(e.to_string()))?;
            let (tools_ref, out_ref, clients) =
                (&tools, &out_dir, PLAYER_CLIENT_ATTEMPTS[clients_index]);
            match with_cookies(
                |extra| async move {
                    run_ytdlp(tools_ref, url, out_ref, basename, clients, format, &extra).await
                },
                Some(trace),
            )
            .await
            {
                Ok(Some(info)) => return Ok((out_dir, info)),
                Ok(None) => return Err(too_long_error()),
                Err(message) => {
                    last_error = message;
                    if is_sign_in_message(&last_error) {
                        return Err(AudioDownloadError(last_error));
                    }
                    if !RETRYABLE
                        .iter()
                        .any(|m| last_error.to_lowercase().contains(m))
                    {
                        return Err(AudioDownloadError(format!("ההורדה נכשלה: {}", last_error)));
                    }
                    // YouTube changes often: the first refusal is the moment to make sure yt-dlp is current
                    if !updated {
                        updated = true;
                        trace.ytdlp_updated = true;
                        let _guard = TOOLS_LOCK.lock().await;
                        self_update(&tools.ytdlp).await;
                        continue;
                    }
                    clients_index += 1;
                }
            }
        }
        Err(AudioDownloadError(format!(
            "ההורדה נכשלה: {} (יוטיוב חסם את ההורדה. נסה שוב בעוד רגע.)",
            last_error
        )))
    })
    .await
}

fn info_str(info: &Value, key: &str) -> String {
    info.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string()
}

fn media_info(info: &Value) -> MediaInfo {
    let track = info_str(info, "track");
    MediaInfo {
        title: if track.is_empty() {
            info_str(info, "title")
        } else {
            track
        },
        artist: info_str(info, "artist"),
        duration: info.get("duration").and_then(Value::as_f64).unwrap_or(0.0),
    }
}

/// Downloaded files named <basename>.* in a folder (finished ones only).
fn downloaded(dir: &Path, basename: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|e| e.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.retain(|p| {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        p.is_file()
            && name.starts_with(&format!("{}.", basename))
            && !name.ends_with(".part")
            && !name.ends_with(".ytdl")
    });
    files.sort();
    files
}

/// Search YouTube through yt-dlp, which needs no API key and uses none of the API's daily quota. Returns up to `count` results
/// as yt-dlp describes them (id, title, channel, duration, view_count, live_status...).
pub async fn search(query: &str, count: usize) -> Result<Vec<Value>, AudioDownloadError> {
    let mut last_error = String::new();
    // YouTube now and then refuses a search for a moment (HTTP 403), and gives it right after
    for attempt in 0..SEARCH_ATTEMPTS {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(2 << attempt)).await;
        }
        let outcome = with_ytdlp_search_slot(async {
            if batch_download_is_paused() {
                return Err("יוטיוב דורש התחברות (ההכנה הושהתה)".into());
            }
            let tools = ensure_tools().await.map_err(|e| e.0)?;
            let tools_ref = &tools;
            with_cookies(
                |extra| async move { run_search(tools_ref, query, count, &extra).await },
                None,
            )
            .await
        })
        .await;
        match outcome {
            Ok(results) => return Ok(results),
            // Needs a sign-in and no cookies are to be had: trying again won't help
            Err(e) if is_sign_in_message(&e) => return Err(AudioDownloadError(e)),
            Err(e) => {
                log::warn(&format!(
                    "yt-dlp search {:?} failed (attempt {}): {}",
                    query,
                    attempt + 1,
                    e
                ));
                last_error = e;
            }
        }
    }
    Err(AudioDownloadError(format!(
        "החיפוש ביוטיוב נכשל: {}",
        last_error
    )))
}

async fn run_search(
    tools: &Tools,
    query: &str,
    count: usize,
    extra: &[String],
) -> Result<Vec<Value>, String> {
    let out = command(&tools.ytdlp)
        .args(extra)
        .args([
            "--no-warnings",
            "--no-progress",
            "--color",
            "never",
            "--flat-playlist",
            "--dump-json",
        ])
        .arg("--")
        .arg(format!("ytsearch{}:{}", count, query))
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(clean_message(&String::from_utf8_lossy(&out.stderr)));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    Ok(stdout
        .lines()
        .filter_map(|l| {
            serde_json::from_str::<Value>(l.trim())
                .ok()
                .filter(Value::is_object)
        })
        .collect())
}

/// Download the audio of a video link and convert it to MP3 (192 kbps). Returns (mp3 bytes, info).
pub async fn download_audio_mp3(url: &str) -> Result<(Vec<u8>, MediaInfo), AudioDownloadError> {
    let started = std::time::Instant::now();
    let mut trace = DownloadTrace::default();
    let url = match normalize_url(url) {
        Ok(u) => u,
        Err(e) => {
            crate::telemetry::record_youtube_download(&crate::telemetry::YoutubeDownloadReport {
                action: "download_audio",
                url: Some(url.to_string()),
                latency_ms: started.elapsed().as_millis() as u64,
                error_stage: Some("normalize_url".into()),
                error_message: Some(e.0.clone()),
                ..Default::default()
            });
            return Err(e);
        }
    };
    let work = tempfile::tempdir().map_err(|e| AudioDownloadError(e.to_string()))?;
    let (out_dir, info) =
        match download_with_retries(&url, work.path(), "audio", AUDIO_FORMAT, &mut trace).await {
            Ok(v) => v,
            Err(e) => {
                crate::telemetry::record_youtube_download(
                    &crate::telemetry::YoutubeDownloadReport {
                        action: "download_audio",
                        url: Some(url),
                        latency_ms: started.elapsed().as_millis() as u64,
                        bot_check_hit: trace.bot_check_hit,
                        cookie_source: trace.cookie_source,
                        retries: trace.retries,
                        ytdlp_updated: trace.ytdlp_updated,
                        error_stage: Some("ytdlp".into()),
                        error_message: Some(e.0.clone()),
                        ..Default::default()
                    },
                );
                return Err(e);
            }
        };
    let file = match downloaded(&out_dir, "audio").into_iter().next() {
        Some(f) => f,
        None => {
            let e = too_long_error();
            crate::telemetry::record_youtube_download(&crate::telemetry::YoutubeDownloadReport {
                action: "download_audio",
                url: Some(url),
                latency_ms: started.elapsed().as_millis() as u64,
                bot_check_hit: trace.bot_check_hit,
                cookie_source: trace.cookie_source,
                retries: trace.retries,
                ytdlp_updated: trace.ytdlp_updated,
                error_stage: Some("filter".into()),
                error_message: Some(e.0.clone()),
                ..Default::default()
            });
            return Err(e);
        }
    };
    let mp3 = match tokio::task::spawn_blocking(move || crate::audio::convert_to_mp3(&file, 192))
        .await
        .map_err(|e| AudioDownloadError(e.to_string()))
        .and_then(|r| r.map_err(|e| AudioDownloadError(format!("ההמרה ל-MP3 נכשלה: {}", e))))
    {
        Ok(b) => b,
        Err(e) => {
            crate::telemetry::record_youtube_download(&crate::telemetry::YoutubeDownloadReport {
                action: "download_audio",
                url: Some(url),
                latency_ms: started.elapsed().as_millis() as u64,
                bot_check_hit: trace.bot_check_hit,
                cookie_source: trace.cookie_source,
                retries: trace.retries,
                ytdlp_updated: trace.ytdlp_updated,
                error_stage: Some("mp3_encode".into()),
                error_message: Some(e.0.clone()),
                ..Default::default()
            });
            return Err(e);
        }
    };
    let mi = media_info(&info);
    crate::telemetry::record_youtube_download(&crate::telemetry::YoutubeDownloadReport {
        action: "download_audio",
        url: Some(url),
        latency_ms: started.elapsed().as_millis() as u64,
        bot_check_hit: trace.bot_check_hit,
        cookie_source: trace.cookie_source,
        retries: trace.retries,
        ytdlp_updated: trace.ytdlp_updated,
        duration_sec: (mi.duration > 0.0).then_some(mi.duration),
        output_bytes: Some(mp3.len() as u64),
        ..Default::default()
    });
    Ok((mp3, mi))
}

/// Download a video with its sound inside work_dir, as an MP4. Returns (video file, info).
pub async fn download_video(
    url: &str,
    work_dir: &Path,
) -> Result<(PathBuf, MediaInfo), AudioDownloadError> {
    let started = std::time::Instant::now();
    let mut trace = DownloadTrace::default();
    let url = match normalize_url(url) {
        Ok(u) => u,
        Err(e) => {
            crate::telemetry::record_youtube_download(&crate::telemetry::YoutubeDownloadReport {
                action: "download_video",
                url: Some(url.to_string()),
                latency_ms: started.elapsed().as_millis() as u64,
                error_stage: Some("normalize_url".into()),
                error_message: Some(e.0.clone()),
                ..Default::default()
            });
            return Err(e);
        }
    };
    let (out_dir, info) =
        match download_with_retries(&url, work_dir, "video", VIDEO_FORMAT, &mut trace).await {
            Ok(v) => v,
            Err(e) => {
                crate::telemetry::record_youtube_download(
                    &crate::telemetry::YoutubeDownloadReport {
                        action: "download_video",
                        url: Some(url),
                        latency_ms: started.elapsed().as_millis() as u64,
                        bot_check_hit: trace.bot_check_hit,
                        cookie_source: trace.cookie_source,
                        retries: trace.retries,
                        ytdlp_updated: trace.ytdlp_updated,
                        error_stage: Some("ytdlp".into()),
                        error_message: Some(e.0.clone()),
                        ..Default::default()
                    },
                );
                return Err(e);
            }
        };
    let files = downloaded(&out_dir, "video");
    let failed = || AudioDownloadError("הורדת הסרטון נכשלה: לא נוצר קובץ וידאו".into());
    let video = match files.len() {
        0 => {
            let e = failed();
            crate::telemetry::record_youtube_download(&crate::telemetry::YoutubeDownloadReport {
                action: "download_video",
                url: Some(url),
                latency_ms: started.elapsed().as_millis() as u64,
                bot_check_hit: trace.bot_check_hit,
                cookie_source: trace.cookie_source,
                retries: trace.retries,
                ytdlp_updated: trace.ytdlp_updated,
                error_stage: Some("missing_output".into()),
                error_message: Some(e.0.clone()),
                ..Default::default()
            });
            return Err(e);
        }
        1 => files[0].clone(),
        _ => {
            // Separate video and audio streams: join them into one MP4, as yt-dlp's FFmpeg merger would
            let target = out_dir.join("video.mp4");
            let (files, t) = (files.clone(), target.clone());
            if let Err(e) =
                tokio::task::spawn_blocking(move || crate::mp4::merge_streams(&files, &t))
                    .await
                    .map_err(|e| AudioDownloadError(e.to_string()))
                    .and_then(|r| {
                        r.map_err(|e| AudioDownloadError(format!("הורדת הסרטון נכשלה: {}", e)))
                    })
            {
                crate::telemetry::record_youtube_download(
                    &crate::telemetry::YoutubeDownloadReport {
                        action: "download_video",
                        url: Some(url),
                        latency_ms: started.elapsed().as_millis() as u64,
                        bot_check_hit: trace.bot_check_hit,
                        cookie_source: trace.cookie_source,
                        retries: trace.retries,
                        ytdlp_updated: trace.ytdlp_updated,
                        error_stage: Some("merge_streams".into()),
                        error_message: Some(e.0.clone()),
                        ..Default::default()
                    },
                );
                return Err(e);
            }
            target
        }
    };
    let mi = media_info(&info);
    let output_bytes = std::fs::metadata(&video).ok().map(|m| m.len());
    crate::telemetry::record_youtube_download(&crate::telemetry::YoutubeDownloadReport {
        action: "download_video",
        url: Some(url),
        latency_ms: started.elapsed().as_millis() as u64,
        bot_check_hit: trace.bot_check_hit,
        cookie_source: trace.cookie_source,
        retries: trace.retries,
        ytdlp_updated: trace.ytdlp_updated,
        duration_sec: (mi.duration > 0.0).then_some(mi.duration),
        output_bytes,
        ..Default::default()
    });
    Ok((video, mi))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            normalize_url(" www.youtube.com/watch?v=x ").unwrap(),
            "https://www.youtube.com/watch?v=x"
        );
        assert!(normalize_url("ftp://x.com/a").is_err());
        assert!(normalize_url("https://localhost/a").is_err());
        assert!(normalize_url("https://x.com/a b").is_err());
    }

    fn bot() -> String {
        "[youtube] x: Sign in to confirm you’re not a bot. Use --cookies-from-browser or --cookies"
            .into()
    }

    /// An attempt that is refused as a bot unless it is given the cookies of `good` (a browser name), and records its calls
    fn attempt_with(
        good: &'static str,
        calls: std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>>,
    ) -> impl Fn(Vec<String>) -> std::future::Ready<Result<&'static str, String>> {
        move |extra: Vec<String>| {
            calls.lock().unwrap().push(extra.clone());
            std::future::ready(match extra.as_slice() {
                [flag, name] if flag == "--cookies-from-browser" && name == good => Ok("done"),
                [flag, name] if flag == "--cookies-from-browser" && name == "chrome" => {
                    Err("ERROR: Failed to decrypt with DPAPI".to_string())
                }
                [flag, name] if flag == "--cookies-from-browser" && name == "edge" => {
                    Err("could not find edge cookies database".to_string())
                }
                _ => Err(bot()),
            })
        }
    }

    fn browsers() -> Vec<CookieSource> {
        ["chrome", "firefox", "edge"]
            .iter()
            .map(|b| CookieSource::Browser(b.to_string()))
            .collect()
    }

    #[tokio::test]
    async fn no_cookies_unless_youtube_asks() {
        let ok = |_: Vec<String>| std::future::ready(Ok::<_, String>(1));
        assert_eq!(try_sources(None, browsers(), ok).await, Ok((1, None)));
        // Another kind of failure is the answer, with no cookies tried
        let gone = |extra: Vec<String>| {
            assert!(extra.is_empty());
            std::future::ready(Err::<u8, _>("Video unavailable".to_string()))
        };
        assert_eq!(
            try_sources(None, browsers(), gone).await,
            Err(CookieFailure::Other("Video unavailable".into()))
        );
    }

    #[tokio::test]
    async fn the_next_browser_is_tried_when_one_cannot_be_read() {
        let calls: std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>> = Default::default();
        let result = try_sources(None, browsers(), attempt_with("firefox", calls.clone())).await;
        assert_eq!(
            result,
            Ok(("done", Some(CookieSource::Browser("firefox".into()))))
        );
        // Without cookies, then chrome (could not decrypt), then firefox
        let names: Vec<String> = calls
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.last().cloned().unwrap_or_default())
            .collect();
        assert_eq!(names, vec!["", "chrome", "firefox"]);

        // The source that worked is used right away next time, and the others are not tried
        let calls: std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>> = Default::default();
        let result = try_sources(
            Some(CookieSource::Browser("firefox".into())),
            browsers(),
            attempt_with("firefox", calls.clone()),
        )
        .await;
        assert_eq!(result, Ok(("done", None)));
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_cookie_file_goes_through_dash_dash_cookies() {
        let file = CookieSource::File(PathBuf::from("/x/cookies.txt"));
        assert_eq!(file.args(), vec!["--cookies", "/x/cookies.txt"]);
        let attempt = |extra: Vec<String>| {
            std::future::ready(if extra.first().map(String::as_str) == Some("--cookies") {
                Ok(7)
            } else {
                Err(bot())
            })
        };
        assert_eq!(
            try_sources(None, vec![file.clone()], attempt).await,
            Ok((7, Some(file)))
        );
    }

    #[tokio::test]
    async fn nothing_works_is_a_sign_in_failure_with_a_note_per_source() {
        let calls = Default::default();
        let result = try_sources(None, browsers(), attempt_with("opera", calls)).await;
        let Err(CookieFailure::SignIn(notes)) = result else {
            panic!("{:?}", result)
        };
        assert_eq!(notes.len(), 3);
        assert!(notes[0].starts_with("chrome:") && notes[2].starts_with("edge:"));
    }

    #[test]
    fn recognising_yt_dlps_complaints() {
        assert!(is_bot_check(&bot()));
        // The bot check mentions cookies; it is not a cookie problem
        assert!(!is_cookie_error(&bot()));
        assert!(is_cookie_error("ERROR: Failed to decrypt with DPAPI"));
        assert!(is_cookie_error(
            "could not find chrome cookies database in \"/x\""
        ));
        assert!(!is_bot_check("Video unavailable"));
        assert!(is_sign_in_message("יוטיוב דורש התחברות (בדיקת בוט). ..."));
    }

    #[test]
    fn messages() {
        assert_eq!(
            clean_message("\x1b[0;31mERROR:\x1b[0m [youtube] abc: Video unavailable\n"),
            "[youtube] abc: Video unavailable"
        );
    }

    #[tokio::test]
    async fn bounds_download_concurrency_and_decouples_search() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let active_dl = Arc::new(AtomicUsize::new(0));
        let max_active_dl = Arc::new(AtomicUsize::new(0));

        let mut tasks = Vec::new();
        for _ in 0..5 {
            let active = active_dl.clone();
            let max_active = max_active_dl.clone();
            tasks.push(tokio::spawn(async move {
                with_ytdlp_download_slot(async move {
                    let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(cur, Ordering::SeqCst);
                    assert!(is_download_busy());
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                })
                .await;
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }
        assert!(max_active_dl.load(Ordering::SeqCst) <= YTDLP_DOWNLOAD_CONCURRENCY);
        assert!(max_active_dl.load(Ordering::SeqCst) >= 2);
        assert!(!is_download_busy());

        // Saturate all download slots and confirm yt-dlp search runs concurrently without blocking
        let release = Arc::new(tokio::sync::Notify::new());
        let entered = Arc::new(tokio::sync::Barrier::new(YTDLP_DOWNLOAD_CONCURRENCY + 1));
        let mut holders = Vec::new();
        for _ in 0..YTDLP_DOWNLOAD_CONCURRENCY {
            let r = release.clone();
            let b = entered.clone();
            holders.push(tokio::spawn(async move {
                with_ytdlp_download_slot(async move {
                    b.wait().await;
                    r.notified().await;
                })
                .await;
            }));
        }
        entered.wait().await;
        assert!(is_download_busy());

        let search_done = tokio::time::timeout(
            Duration::from_millis(200),
            with_ytdlp_search_slot(async { true }),
        )
        .await;
        release.notify_waiters();
        for h in holders {
            h.await.unwrap();
        }
        assert!(search_done.unwrap());
        assert!(!is_download_busy());
    }
}
