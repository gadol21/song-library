//! Background importers for karaoke videos (file, YouTube link, YouTube search) and CSV batches.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{Map, Value};

use crate::song::Song;
use crate::{bpm, csv_import, h264, karaoke_search, storage, youtube};

#[derive(Clone, Debug)]
pub struct SearchPick {
    pub title: String,
    pub channel: String,
    pub duration: String,
    pub views: String,
    pub url: String,
    pub is_top: bool,
}

/// Extracts top pick + alternatives from `karaoke_search::find_karaoke` / `find_singer` JSON.
pub fn parse_search_results(map: &Map<String, Value>) -> Vec<SearchPick> {
    let mut out = Vec::new();
    let parse_one = |v: &Value, is_top: bool| -> Option<SearchPick> {
        let obj = v.as_object()?;
        let url = obj.get("url").and_then(Value::as_str)?.to_string();
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let channel = obj
            .get("channel")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let dur_sec = obj.get("duration_seconds").and_then(Value::as_u64);
        let duration = dur_sec
            .map(|s| format!("{:02}:{:02}", s / 60, s % 60))
            .unwrap_or_default();
        let views = obj
            .get("view_count")
            .and_then(Value::as_u64)
            .map(format_views)
            .unwrap_or_default();
        Some(SearchPick {
            title,
            channel,
            duration,
            views,
            url,
            is_top,
        })
    };

    if let Some(pick) = map.get("pick").and_then(|v| parse_one(v, true)) {
        out.push(pick);
    }
    if let Some(alts) = map.get("alternatives").and_then(Value::as_array) {
        for alt in alts {
            if let Some(p) = parse_one(alt, false) {
                out.push(p);
            }
        }
    }
    out
}

fn format_views(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M צפיות", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{}K צפיות", n / 1_000)
    } else {
        format!("{} צפיות", n)
    }
}

/// Imports a local MP4 karaoke file into the library (validating H.264/AAC and measuring BPM).
pub fn import_local_video(path: &Path, title: &str, artist: &str) -> Result<Song, String> {
    let info = h264::probe(path)?;
    let final_title = if !title.trim().is_empty() {
        title.trim().to_string()
    } else {
        path.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "סרטון קריוקי".into())
    };
    let tempo = bpm::detect(path);
    storage::import_video_song(&final_title, artist.trim(), "", info.duration, tempo, path)
}

/// Downloads a YouTube karaoke video, probes it, detects BPM, and stores it as a video song.
pub async fn import_youtube_video(url: &str, title: &str, artist: &str) -> Result<Song, String> {
    let work_dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let (video_path, media) = youtube::download_video(url, work_dir.path())
        .await
        .map_err(|e| e.0)?;
    let info = h264::probe(&video_path)?;
    let final_title = if !title.trim().is_empty() {
        title.trim().to_string()
    } else if !media.title.trim().is_empty() {
        media.title.trim().to_string()
    } else {
        "סרטון קריוקי".into()
    };
    let tempo = {
        let p = video_path.clone();
        tokio::task::spawn_blocking(move || bpm::detect(&p))
            .await
            .ok()
            .flatten()
    };
    storage::import_video_song(
        &final_title,
        artist.trim(),
        url.trim(),
        info.duration,
        tempo,
        &video_path,
    )
}

// ---------------------------------------------------------------------------
// CSV Batch Import State & Runner
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct CsvProgress {
    pub running: bool,
    pub done: bool,
    pub cancelled: bool,
    pub total: usize,
    pub index: usize,
    pub imported: usize,
    pub skipped: usize,
    pub failed: usize,
    pub current_song: String,
    pub step: String,
    pub recent_failures: Vec<String>,
    pub fatal_error: Option<String>,
    pub started_at: Instant,
}

impl Default for CsvProgress {
    fn default() -> Self {
        Self {
            running: false,
            done: false,
            cancelled: false,
            total: 0,
            index: 0,
            imported: 0,
            skipped: 0,
            failed: 0,
            current_song: String::new(),
            step: String::new(),
            recent_failures: Vec::new(),
            fatal_error: None,
            started_at: Instant::now(),
        }
    }
}

pub fn run_csv_import_job(
    rows: Vec<csv_import::Row>,
    progress: Arc<Mutex<CsvProgress>>,
    cancel: Arc<AtomicBool>,
    rt: tokio::runtime::Handle,
) {
    let total = rows.len();
    if let Ok(mut p) = progress.lock() {
        *p = CsvProgress {
            running: true,
            total,
            started_at: Instant::now(),
            step: "מתחיל ייבוא...".into(),
            ..CsvProgress::default()
        };
    }

    std::thread::spawn(move || {
        let mut consecutive_dl_failures = 0usize;
        for (idx, row) in rows.into_iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                if let Ok(mut p) = progress.lock() {
                    p.cancelled = true;
                    p.step = "נעצר לפי בקשת המשתמש".into();
                }
                break;
            }
            let label = if row.artist.is_empty() {
                row.title.clone()
            } else {
                format!("{} — {}", row.title, row.artist)
            };
            if let Ok(mut p) = progress.lock() {
                p.index = idx + 1;
                p.current_song = label.clone();
                p.step = "בודק אם השיר כבר קיים...".into();
            }

            // Skip songs already in the library
            let existing = storage::list_songs(None);
            let dup = existing.iter().any(|s| {
                csv_import::is_same_song(&row.title, &row.artist, s.title(), s.artist())
                    || (!row.url.is_empty()
                        && s.youtube_url
                            .as_deref()
                            .is_some_and(|u| u.trim() == row.url.trim()))
            });
            if dup {
                if let Ok(mut p) = progress.lock() {
                    p.skipped += 1;
                }
                continue;
            }

            let url = if !row.url.is_empty() {
                row.url.clone()
            } else {
                if let Ok(mut p) = progress.lock() {
                    p.step = "מחפש סרטון קריוקי ביוטיוב...".into();
                }
                match rt.block_on(karaoke_search::find_karaoke(&row.title, &row.artist, "")) {
                    Ok(map) => {
                        let picks = parse_search_results(&map);
                        if let Some(first) = picks.first() {
                            first.url.clone()
                        } else {
                            if let Ok(mut p) = progress.lock() {
                                p.failed += 1;
                                push_failure(
                                    &mut p.recent_failures,
                                    format!("{}: לא נמצאו תוצאות", label),
                                );
                            }
                            continue;
                        }
                    }
                    Err(e) => {
                        let fatal = karaoke_search::is_fatal(&e);
                        if let Ok(mut p) = progress.lock() {
                            p.failed += 1;
                            push_failure(&mut p.recent_failures, format!("{}: {}", label, e.0));
                            if fatal {
                                p.fatal_error = Some(e.0.clone());
                            }
                        }
                        if fatal {
                            break;
                        }
                        continue;
                    }
                }
            };

            if let Ok(mut p) = progress.lock() {
                p.step = "מוריד ושומר סרטון MP4...".into();
            }
            match rt.block_on(import_youtube_video(&url, &row.title, &row.artist)) {
                Ok(_) => {
                    consecutive_dl_failures = 0;
                    if let Ok(mut p) = progress.lock() {
                        p.imported += 1;
                    }
                }
                Err(e) => {
                    consecutive_dl_failures += 1;
                    let first_line = e.lines().next().unwrap_or(&e);
                    if let Ok(mut p) = progress.lock() {
                        p.failed += 1;
                        push_failure(&mut p.recent_failures, format!("{}: {}", label, first_line));
                        if consecutive_dl_failures >= 5 {
                            p.fatal_error =
                                Some("5 הורדות נכשלו ברצף — הייבוא נעצר כדי למנוע חסימה.".into());
                        }
                    }
                    if consecutive_dl_failures >= 5 {
                        break;
                    }
                }
            }
        }

        if let Ok(mut p) = progress.lock() {
            p.running = false;
            p.done = true;
            if p.fatal_error.is_none() && !p.cancelled {
                p.step = "הייבוא הסתיים!".into();
            }
        }
    });
}

fn push_failure(list: &mut Vec<String>, entry: String) {
    list.push(entry);
    if list.len() > 8 {
        list.remove(0);
    }
}
