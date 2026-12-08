//! UI preferences (theme, video export options), kept in `ui-settings.json` in the settings folder.
//!
//! The page used to keep these in the browser's localStorage, but the desktop app serves the page on a new random
//! port at every launch and localStorage belongs to one origin (port included), so it forgot them on every restart.
//! A file next to .env works the same for the website and the desktop app.

use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::{Map, Value};

pub const FILE_NAME: &str = "ui-settings.json";
pub const THEMES: [&str; 3] = ["original", "dark", "light"];
pub const DEFAULT_THEME: &str = "original";
pub const FPS_MIN: f64 = 1.0;
pub const FPS_MAX: f64 = 30.0;
pub const SLIDE_SEC_MIN: f64 = 1.0;
pub const SLIDE_SEC_MAX: f64 = 300.0;

/// Serializes read-modify-write cycles (two tabs saving at once must not lose either change).
static LOCK: Mutex<()> = Mutex::new(());

fn path() -> PathBuf {
    crate::config::paths().home.join(FILE_NAME)
}

/// The saved settings; an empty map when the file is missing or unreadable (the page then uses its defaults).
pub fn load() -> Map<String, Value> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    read()
}

fn read() -> Map<String, Value> {
    let Ok(text) = std::fs::read_to_string(path()) else {
        return Map::new();
    };
    match serde_json::from_str::<Value>(&text) {
        // Drop anything a hand edit broke rather than handing it to the page
        Ok(Value::Object(saved)) => saved
            .into_iter()
            .filter(|(k, v)| validate(k, v).is_ok())
            .collect(),
        _ => Map::new(),
    }
}

/// The saved theme, or the default.
pub fn theme() -> String {
    load()
        .get("theme")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_THEME)
        .to_string()
}

/// Check one setting. Only known keys with valid values are accepted.
fn validate(key: &str, value: &Value) -> Result<(), String> {
    match key {
        "theme" => match value.as_str() {
            Some(t) if THEMES.contains(&t) => Ok(()),
            _ => Err(format!("theme must be one of: {}", THEMES.join(", "))),
        },
        "video_export" => {
            let obj = value.as_object().ok_or("video_export must be an object")?;
            match obj.get("fps").and_then(Value::as_f64) {
                Some(fps) if (FPS_MIN..=FPS_MAX).contains(&fps) => {}
                _ => {
                    return Err(format!(
                        "video_export.fps must be a number from {} to {}",
                        FPS_MIN, FPS_MAX
                    ))
                }
            }
            // `mode` (constant/variable frame rate) is left over from files saved before variable frame rate was
            // removed: still accepted so those files load, but nothing reads it
            match obj.get("mode") {
                None | Some(Value::String(_)) => {}
                _ => return Err("video_export.mode must be a string".into()),
            }
            for dur_key in ["hida_question_sec", "hida_answer_sec", "custom_slide_sec"] {
                if let Some(v) = obj.get(dur_key) {
                    match v.as_f64() {
                        Some(sec) if (SLIDE_SEC_MIN..=SLIDE_SEC_MAX).contains(&sec) => {}
                        _ => {
                            return Err(format!(
                                "video_export.{} must be a number from {} to {}",
                                dur_key, SLIDE_SEC_MIN, SLIDE_SEC_MAX
                            ))
                        }
                    }
                }
            }
            if obj.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "mode" | "fps" | "hida_question_sec" | "hida_answer_sec" | "custom_slide_sec"
                )
            }) {
                return Err(
                    "video_export takes only fps, hida_question_sec, hida_answer_sec, custom_slide_sec"
                        .into(),
                );
            }
            Ok(())
        }
        _ => Err(format!("Unknown setting: {}", key)),
    }
}

/// Merge `changes` into the saved settings and write them. All changes are checked first, so a bad one saves nothing.
pub fn update(changes: Map<String, Value>) -> Result<Map<String, Value>, String> {
    for (key, value) in &changes {
        validate(key, value)?;
    }
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut settings = read();
    settings.extend(changes);
    let text = serde_json::to_string_pretty(&Value::Object(settings.clone()))
        .map_err(|e| e.to_string())?;
    // Write a temporary file and rename it over the old one, so a crash never leaves half a file
    let target = path();
    let temp = target.with_extension("json.tmp");
    std::fs::write(&temp, text)
        .and_then(|_| std::fs::rename(&temp, &target))
        .map_err(|e| e.to_string())?;
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::validate;
    use serde_json::json;

    #[test]
    fn accepts_known_settings() {
        for theme in ["original", "dark", "light"] {
            assert!(validate("theme", &json!(theme)).is_ok());
        }
        assert!(validate("video_export", &json!({"fps": 20})).is_ok());
        assert!(validate("video_export", &json!({"fps": 2.5})).is_ok());
        assert!(validate(
            "video_export",
            &json!({"fps": 20, "hida_question_sec": 10, "hida_answer_sec": 6, "custom_slide_sec": 5})
        )
        .is_ok());
        // saved before variable frame rate was removed
        assert!(validate("video_export", &json!({"mode": "variable", "fps": 5})).is_ok());
    }

    #[test]
    fn rejects_unknown_or_invalid_settings() {
        assert!(validate("theme", &json!("blue")).is_err());
        assert!(validate("theme", &json!(1)).is_err());
        assert!(validate("other", &json!("x")).is_err());
        assert!(validate("video_export", &json!({"fps": 0})).is_err());
        assert!(validate("video_export", &json!({"fps": 31})).is_err());
        assert!(validate("video_export", &json!({"fps": "20"})).is_err());
        assert!(validate("video_export", &json!({})).is_err());
        assert!(validate("video_export", &json!({"fps": 5, "x": 1})).is_err());
        assert!(validate("video_export", &json!({"fps": 5, "mode": 1})).is_err());
    }
}
