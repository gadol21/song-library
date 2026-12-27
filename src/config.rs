//! Where things live: the settings folder (SINGALONG_HOME), the .env in it, and the data/exports folders.

use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

pub const APP_NAME: &str = "Sing-Along Studio";

/// Default constant localhost port for the Streamable HTTP MCP server (`http://127.0.0.1:8765/mcp`).
pub const DEFAULT_MCP_PORT: u16 = 8765;

/// Parse the configured MCP port from `SINGALONG_MCP_PORT` (loaded from `.env` or environment).
/// Unset/empty uses `DEFAULT_MCP_PORT`; `"0"`, `"off"`, `"false"`, `"disabled"`, or `"none"` disables MCP.
pub fn parse_mcp_port(raw: Option<&str>) -> Option<u16> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Some(DEFAULT_MCP_PORT);
    };
    let lower = val.to_ascii_lowercase();
    if matches!(lower.as_str(), "0" | "off" | "false" | "disabled" | "none") {
        return None;
    }
    match val.parse::<u16>() {
        Ok(port) if port > 0 => Some(port),
        _ => {
            crate::log::warn(&format!(
                "Invalid SINGALONG_MCP_PORT '{}'; falling back to default {}",
                val, DEFAULT_MCP_PORT
            ));
            Some(DEFAULT_MCP_PORT)
        }
    }
}

/// Configured constant localhost port for the MCP server, or `None` if explicitly disabled.
pub fn mcp_port() -> Option<u16> {
    let raw = std::env::var("SINGALONG_MCP_PORT").ok();
    parse_mcp_port(raw.as_deref())
}

/// Parse whether Gemini-backed MCP tools (`prepare_song`, `prepare_batch`, `retry_song`, `control_batch`)
/// should be exposed by the local MCP server. Disabled by default so external agents like Antigravity (`agy`)
/// do not invoke paid Gemini API workflows unless explicitly opted in with `SINGALONG_MCP_GEMINI_TOOLS=1`.
pub fn parse_mcp_gemini_tools(raw: Option<&str>) -> bool {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    matches!(
        val.to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Whether the local MCP server should expose Gemini-backed song preparation tools (default: `false`).
pub fn mcp_gemini_tools_enabled() -> bool {
    let raw = std::env::var("SINGALONG_MCP_GEMINI_TOOLS").ok();
    parse_mcp_gemini_tools(raw.as_deref())
}

pub struct Paths {
    /// Holds .env and bin/; relative data paths are relative to it
    pub home: PathBuf,
    pub songs: PathBuf,
    pub performances: PathBuf,
    pub slides: PathBuf,
    pub presentations: PathBuf,
    pub videos: PathBuf,
    /// Helper programs downloaded on first use (yt-dlp and its JavaScript runtime)
    pub bin: PathBuf,
}

static PATHS: OnceLock<Paths> = OnceLock::new();

pub fn paths() -> &'static Paths {
    PATHS.get().expect("config::init must run first")
}

pub fn try_paths() -> Option<&'static Paths> {
    PATHS.get()
}

/// The settings folder: SINGALONG_HOME, else %APPDATA%\Sing-Along Studio for the desktop app,
/// else the current folder (the project folder when started with run.bat / run.sh).
pub fn default_home(desktop: bool) -> PathBuf {
    if let Some(home) = std::env::var_os("SINGALONG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home);
    }
    if desktop {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        return base.join(APP_NAME);
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// Like Python's Path.resolve() for a path that may not exist: absolute, with "." and ".." removed.
pub fn resolve(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Folder from an environment variable; ~ is expanded and relative paths are relative to home.
fn env_dir(home: &Path, name: &str, default: &str) -> PathBuf {
    let raw = std::env::var(name).unwrap_or_default();
    let raw = raw.trim().trim_matches('"').trim_matches('\'');
    let raw = if raw.is_empty() { default } else { raw };
    let mut path = PathBuf::from(raw);
    if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
        if let Some(h) = home_dir() {
            path = h.join(raw[1..].trim_start_matches(['/', '\\']));
        }
    }
    if path.is_absolute() {
        path
    } else {
        resolve(&home.join(path))
    }
}

/// One .env line as python-dotenv read it: `KEY=value`, optional `export `, `#` comments. An unquoted value is taken
/// as written (so Windows paths with backslashes work) up to a " #" comment; 'single quoted' is literal;
/// "double quoted" understands escapes such as \n, \t, \" and \\.
pub fn parse_env_line(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let line = line
        .strip_prefix("export ")
        .map(str::trim_start)
        .unwrap_or(line);
    let (key, rest) = line.split_once('=')?;
    let key = key.trim();
    if key.is_empty() || key.contains(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim_start();
    let value = if let Some(body) = rest.strip_prefix('\'') {
        body.find('\'').map_or(body, |end| &body[..end]).to_string()
    } else if let Some(body) = rest.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = body.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some(o @ ('"' | '\\' | '\'')) => out.push(o),
                    Some(o) => {
                        out.push('\\');
                        out.push(o);
                    }
                    None => out.push('\\'),
                },
                c => out.push(c),
            }
        }
        out
    } else {
        let end = rest
            .find(" #")
            .or_else(|| rest.find("\t#"))
            .unwrap_or(rest.len());
        rest[..end].trim_end().to_string()
    };
    Some((key.to_string(), value))
}

/// Set variables from a .env file without overriding ones that are already set (like python-dotenv).
fn load_env_file(path: &Path) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    for (key, value) in text
        .trim_start_matches('\u{feff}')
        .lines()
        .filter_map(parse_env_line)
    {
        if std::env::var_os(&key).is_none() {
            std::env::set_var(key, value);
        }
    }
}

/// Load .env from the settings folder (without overriding real environment variables) and fix the folders.
pub fn init(home: PathBuf) -> &'static Paths {
    let home = resolve(&home);
    load_env_file(&home.join(".env"));
    let data = env_dir(&home, "SINGALONG_DATA_DIR", "data");
    let exports = env_dir(&home, "SINGALONG_EXPORTS_DIR", "exports");
    let paths = Paths {
        bin: home.join("bin"),
        songs: data.join("songs"),
        performances: data.join("performances"),
        slides: data.join("slides"),
        presentations: exports.join("presentations"),
        videos: exports.join("videos"),
        home,
    };
    PATHS.get_or_init(|| paths)
}

/// Placeholder sent instead of an API key when API_KEYS_FROM_PROXY is on: an HTTPS proxy in front of the app (e.g. a
/// Claude Code cloud session's egress proxy) replaces the `x-goog-api-key` header with the real key.
pub const PROXY_KEY_PLACEHOLDER: &str = "injected-by-proxy";

/// The first non-empty of these environment variables; with none set, the placeholder when API_KEYS_FROM_PROXY
/// is on (1/true/yes), else None.
pub fn api_key(vars: &[&str]) -> Option<String> {
    for name in vars {
        let value = std::env::var(name).unwrap_or_default();
        let value = value.trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    let from_proxy = std::env::var("API_KEYS_FROM_PROXY")
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    matches!(from_proxy.as_str(), "1" | "true" | "yes").then(|| PROXY_KEY_PLACEHOLDER.to_string())
}

/// Make sure the data and export folders exist (Python: init_db).
pub fn ensure_dirs() {
    let p = paths();
    for dir in [
        &p.songs,
        &p.performances,
        &p.slides,
        &p.presentations,
        &p.videos,
    ] {
        let _ = std::fs::create_dir_all(dir);
    }
}

/// Delete the decks and videos exported by the previous run: they are only kept until the user has saved or
/// downloaded them, and videos are large. Only .pptx/.mp4 files directly in the two export folders are touched, since
/// SINGALONG_EXPORTS_DIR may point at a folder the user keeps other things in.
pub fn clear_exports() {
    let p = paths();
    for (dir, ext) in [(&p.presentations, "pptx"), (&p.videos, "mp4")] {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for path in entries.flatten().map(|e| e.path()) {
            if path.is_file()
                && path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case(ext))
            {
                if let Err(e) = std::fs::remove_file(&path) {
                    crate::log::warn(&format!(
                        "Could not delete old export {}: {}",
                        path.display(),
                        e
                    ));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_env_line, parse_mcp_gemini_tools, parse_mcp_port, DEFAULT_MCP_PORT};

    fn p(l: &str) -> Option<(String, String)> {
        parse_env_line(l)
    }

    #[test]
    fn mcp_port_parsing_handles_default_custom_and_disable() {
        assert_eq!(parse_mcp_port(None), Some(DEFAULT_MCP_PORT));
        assert_eq!(parse_mcp_port(Some("  ")), Some(DEFAULT_MCP_PORT));
        assert_eq!(parse_mcp_port(Some("9123")), Some(9123));
        assert_eq!(parse_mcp_port(Some("0")), None);
        assert_eq!(parse_mcp_port(Some("off")), None);
        assert_eq!(parse_mcp_port(Some("FALSE")), None);
        assert_eq!(parse_mcp_port(Some("disabled")), None);
        assert_eq!(parse_mcp_port(Some("not-a-port")), Some(DEFAULT_MCP_PORT));
    }

    #[test]
    fn mcp_gemini_tools_defaults_off_and_accepts_truthy_values() {
        assert!(!parse_mcp_gemini_tools(None));
        assert!(!parse_mcp_gemini_tools(Some("")));
        assert!(!parse_mcp_gemini_tools(Some("0")));
        assert!(!parse_mcp_gemini_tools(Some("false")));
        assert!(!parse_mcp_gemini_tools(Some("off")));
        assert!(parse_mcp_gemini_tools(Some("1")));
        assert!(parse_mcp_gemini_tools(Some("true")));
        assert!(parse_mcp_gemini_tools(Some("TRUE")));
        assert!(parse_mcp_gemini_tools(Some("yes")));
        assert!(parse_mcp_gemini_tools(Some("on")));
    }

    #[test]
    fn env_lines_like_python_dotenv() {
        assert_eq!(
            p(r"SINGALONG_DATA_DIR=C:\Users\omerk\Downloads\Nurit\data"),
            Some((
                "SINGALONG_DATA_DIR".into(),
                r"C:\Users\omerk\Downloads\Nurit\data".into()
            ))
        );
        assert_eq!(p("A='x y'  # c"), Some(("A".into(), "x y".into())));
        assert_eq!(p(r#"A="a\nb" # c"#), Some(("A".into(), "a\nb".into())));
        assert_eq!(p("export A=1 # c"), Some(("A".into(), "1".into())));
        assert_eq!(p("A="), Some(("A".into(), String::new())));
        assert_eq!(p("# A=1"), None);
        assert_eq!(
            p("A=b#notcomment"),
            Some(("A".into(), "b#notcomment".into()))
        );
    }
}
