//! Songs and performances stored as files (the Python app's database.py).
//!
//! DATA_DIR/songs/<id>/ holds song.json, audio.* and a generated lyrics.lrc; DATA_DIR/performances/<id>.json
//! holds a setlist. A song is a `Song` (see `song.rs`): the fields the server reads are typed, and any other field the
//! page sends is stored as is. Performances are loose JSON objects.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

use crate::background;
use crate::config::{ensure_dirs, paths};
use crate::log;
use crate::py::{self, Dict};
use crate::song::{Bpm, Hida, Song, Verse};

pub fn detect_language(text: &str) -> &'static str {
    if text.chars().any(|c| ('\u{0590}'..='\u{05FF}').contains(&c)) {
        "he"
    } else {
        "en"
    }
}

/// A filesystem-safe id from a title (Hebrew and English friendly).
pub fn slugify(text: &str) -> String {
    // Python: re.sub(r'[^\w֐-׿\s-]', '', text).strip(), then whitespace/underscore runs -> "-", lowercased
    let kept: String = text
        .chars()
        .filter(|&c| {
            py::is_word(c) || ('\u{0590}'..='\u{05FF}').contains(&c) || py::is_space(c) || c == '-'
        })
        .collect();
    let clean = py::strip(&kept);
    let mut slug = String::new();
    let mut in_run = false;
    for c in clean.chars() {
        if py::is_space(c) || c == '_' {
            if !in_run {
                slug.push('-');
            }
            in_run = true;
        } else {
            slug.push(c);
            in_run = false;
        }
    }
    let slug = py::lower(&slug);
    if slug.is_empty() {
        format!("song-{}", py::time_now() as i64)
    } else {
        slug
    }
}

/// Seconds as an LRC tag [mm:ss.xx].
pub fn format_lrc_time(seconds: f64) -> String {
    let mins = (seconds / 60.0).floor();
    let secs = seconds - 60.0 * mins; // Python's float % for non-negative values
    let secs = if secs < 0.0 { secs + 60.0 } else { secs };
    format!("[{:02}:{:05.2}]", mins as i64, secs)
}

/// End time of a verse; falls back to start + 5s when it has none.
fn verse_end(verse: &Verse) -> f64 {
    verse.end_time.unwrap_or_else(|| verse.start() + 5.0)
}

/// The verses as LRC text.
pub fn generate_lrc(verses: &[Verse], title: &str, artist: &str) -> String {
    let mut lines = vec![
        format!("[ti:{}]", title),
        format!("[ar:{}]", artist),
        "[by:Sing-Along Studio]".into(),
        String::new(),
    ];
    let mut sorted: Vec<&Verse> = verses.iter().collect();
    sorted.sort_by(|a, b| {
        a.start()
            .partial_cmp(&b.start())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for verse in sorted {
        let tag = format_lrc_time(verse.start());
        for (idx, line) in py::strip(verse.text()).split('\n').enumerate() {
            let line = py::strip(line);
            if !line.is_empty() {
                if idx == 0 {
                    lines.push(format!("{} {}", tag, line));
                } else {
                    lines.push(line.to_string());
                }
            }
        }
        lines.push(String::new());
    }
    lines.join("\n")
}

/// The song's AI-generated slide background (`background.jpg` or `background.png`), used when its theme is "ai".
pub const BACKGROUND_FILE: &str = "background.png";
pub const BACKGROUND_FILE_JPG: &str = "background.jpg";

fn existing_background_file(folder: &Path) -> Option<PathBuf> {
    for name in [BACKGROUND_FILE_JPG, BACKGROUND_FILE] {
        let path = folder.join(name);
        if path.exists() {
            return Some(path);
        }
    }
    None
}

/// Store a song's AI background (normalized JPEG or PNG), removing any previous copy with the other extension.
pub fn save_background(song_id: &str, bytes: &[u8]) -> std::io::Result<()> {
    let folder = paths().songs.join(song_id);
    std::fs::create_dir_all(&folder)?;
    let _refresh = RefreshOnDrop(song_id.to_string());
    let (target, other) = if bytes.starts_with(&[0xFF, 0xD8]) {
        (BACKGROUND_FILE_JPG, BACKGROUND_FILE)
    } else {
        (BACKGROUND_FILE, BACKGROUND_FILE_JPG)
    };
    write_atomic(&folder.join(target), bytes)?;
    let stale = folder.join(other);
    if stale.exists() {
        let _ = std::fs::remove_file(stale);
    }
    Ok(())
}

fn remove_background_files(folder: &Path) -> std::io::Result<bool> {
    let mut removed = false;
    for name in [BACKGROUND_FILE_JPG, BACKGROUND_FILE] {
        let path = folder.join(name);
        if path.exists() {
            std::fs::remove_file(path)?;
            removed = true;
        }
    }
    Ok(removed)
}

/// Remove a song's stored AI background (`background.jpg` / `background.png`), if any.
pub fn delete_background(song_id: &str) -> std::io::Result<()> {
    let folder = paths().songs.join(song_id);
    if remove_background_files(&folder)? {
        let _refresh = RefreshOnDrop(song_id.to_string());
    }
    Ok(())
}

/// The song's raw speech-to-text response (with the shift that was used to move it onto the karaoke timeline)
pub const TRANSCRIPT_FILE: &str = "transcript.json";

pub fn save_transcript(song_id: &str, json: &Value) -> std::io::Result<()> {
    let folder = paths().songs.join(song_id);
    std::fs::create_dir_all(&folder)?;
    let _refresh = RefreshOnDrop(song_id.to_string());
    write_atomic(
        &folder.join(TRANSCRIPT_FILE),
        &serde_json::to_vec_pretty(json).map_err(std::io::Error::other)?,
    )
}

pub fn read_transcript(song_id: &str) -> Option<Value> {
    let text = std::fs::read_to_string(transcript_path(song_id)).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn delete_transcript(song_id: &str) -> std::io::Result<()> {
    let path = transcript_path(song_id);
    if path.exists() {
        let _refresh = RefreshOnDrop(song_id.to_string());
        std::fs::remove_file(path)?;
    }
    Ok(())
}

pub fn transcript_path(song_id: &str) -> PathBuf {
    paths().songs.join(song_id).join(TRANSCRIPT_FILE)
}

pub fn background_path(song_id: &str) -> PathBuf {
    let folder = paths().songs.join(song_id);
    existing_background_file(&folder).unwrap_or_else(|| folder.join(BACKGROUND_FILE))
}

/// Safe path to a hida image inside a song's folder. Only `hida-*` filenames without path separators are accepted.
pub fn hida_image_path(song_id: &str, filename: &str) -> Option<PathBuf> {
    if !filename.starts_with("hida-")
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
    {
        return None;
    }
    Some(paths().songs.join(song_id).join(filename))
}

/// Store one hida image inside `songs/<song_id>/`.
pub fn save_hida_image(song_id: &str, filename: &str, bytes: &[u8]) -> std::io::Result<()> {
    let Some(target) = hida_image_path(song_id, filename) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid hida image filename",
        ));
    };
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _refresh = RefreshOnDrop(song_id.to_string());
    write_atomic(&target, bytes)
}

/// Remove any `hida-*` image files in `songs/<song_id>/` that are no longer referenced by `song.hidot`.
pub fn cleanup_unused_hida_images(song_id: &str, hidot: &[crate::song::Hida]) {
    let folder = paths().songs.join(song_id);
    let Ok(entries) = std::fs::read_dir(&folder) else {
        return;
    };
    let mut keep = std::collections::HashSet::<&str>::new();
    for h in hidot {
        if let Some(q) = h.question_image.as_deref() {
            keep.insert(q);
        }
        if let Some(a) = h.answer_image.as_deref() {
            keep.insert(a);
        }
    }
    for entry in entries.flatten() {
        let name = file_name(&entry.path());
        if name.starts_with("hida-") && !keep.contains(name.as_str()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The song folder's audio.* files, in directory order (the first one is the song's audio).
fn audio_files(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .to_lowercase()
                .starts_with("audio.")
        })
        .map(|e| e.path())
        .collect()
}

/// The song folder's audio-full.* files: the karaoke audio as it was before it was cut to the sung part
fn full_audio_files(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .to_lowercase()
                .starts_with("audio-full.")
        })
        .map(|e| e.path())
        .collect()
}

/// The full-length karaoke audio kept beside a cut one: its bytes and extension (with the dot)
pub fn full_audio(song_id: &str) -> Option<(Vec<u8>, String)> {
    let folder = paths().songs.join(song_id);
    let path = full_audio_files(&folder).into_iter().next()?;
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    std::fs::read(&path).ok().map(|bytes| (bytes, ext))
}

/// Keep `bytes` as the song's full-length karaoke audio (replacing an earlier one), or with None forget it
pub fn set_full_audio(song_id: &str, full: Option<(&[u8], &str)>) -> std::io::Result<()> {
    let _guard = song_file_lock();
    let _refresh = RefreshOnDrop(song_id.to_string());
    let folder = paths().songs.join(song_id);
    if let Some((bytes, ext)) = full {
        let target = folder.join(format!("audio-full{}", ext));
        write_atomic(&target, bytes)?;
        for old in full_audio_files(&folder) {
            if old != target {
                let _ = std::fs::remove_file(old);
            }
        }
    } else {
        for old in full_audio_files(&folder) {
            let _ = std::fs::remove_file(old);
        }
    }
    Ok(())
}

/// The song folder's audio-pitched.* files: the pitch-shifted copy of `audio.*` when `pitch_semitones != 0`
fn pitched_audio_files(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .to_lowercase()
                .starts_with("audio-pitched.")
        })
        .map(|e| e.path())
        .collect()
}

/// The song folder's video-pitched.* files: the pitch-shifted copy of `video.*` when `pitch_semitones != 0`
fn pitched_video_files(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .to_lowercase()
                .starts_with("video-pitched.")
        })
        .map(|e| e.path())
        .collect()
}

/// Store the pitch-shifted karaoke MP3 (`audio-pitched.mp3`), or with `None` delete any pitched audio copy.
pub fn set_pitched_audio(song_id: &str, mp3: Option<&[u8]>) -> std::io::Result<()> {
    let _guard = song_file_lock();
    let _refresh = RefreshOnDrop(song_id.to_string());
    let folder = paths().songs.join(song_id);
    if let Some(bytes) = mp3 {
        std::fs::create_dir_all(&folder)?;
        let target = folder.join("audio-pitched.mp3");
        write_atomic(&target, bytes)?;
        for old in pitched_audio_files(&folder) {
            if old != target {
                let _ = std::fs::remove_file(old);
            }
        }
    } else {
        for old in pitched_audio_files(&folder) {
            let _ = std::fs::remove_file(old);
        }
    }
    Ok(())
}

/// A dot-prefixed temporary path inside the song folder for writing a new `video-pitched.mp4` before atomic rename.
pub fn pitched_video_temp_path(song_id: &str) -> PathBuf {
    paths().songs.join(song_id).join(".video-pitched.mp4.tmp")
}

/// Move a freshly written pitch-shifted MP4 into `video-pitched.mp4`, or with `None` delete any pitched video copy.
pub fn set_pitched_video_from_temp(song_id: &str, temp_path: Option<&Path>) -> std::io::Result<()> {
    let _guard = song_file_lock();
    let _refresh = RefreshOnDrop(song_id.to_string());
    let folder = paths().songs.join(song_id);
    if let Some(tmp) = temp_path {
        let target = folder.join("video-pitched.mp4");
        if std::fs::rename(tmp, &target).is_err() {
            std::fs::copy(tmp, &target)?;
            let _ = std::fs::remove_file(tmp);
        }
        for old in pitched_video_files(&folder) {
            if old != target {
                let _ = std::fs::remove_file(old);
            }
        }
    } else {
        for old in pitched_video_files(&folder) {
            let _ = std::fs::remove_file(old);
        }
    }
    Ok(())
}

/// Moves the stored transcript's `offset_seconds` (heard times -> karaoke timeline) by `delta` seconds, when the karaoke audio
/// lost its first seconds. Does nothing for a song without a transcript.
pub fn shift_transcript(song_id: &str, delta: f64) -> std::io::Result<()> {
    let path = transcript_path(song_id);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let Ok(mut transcript) = serde_json::from_str::<Value>(&text) else {
        return Ok(());
    };
    let offset = transcript
        .get("offset_seconds")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if let Some(map) = transcript.as_object_mut() {
        map.insert("offset_seconds".into(), Value::from(offset + delta));
        map.remove("karaoke_sha256");
        map.remove("sync_agreement");
        write_atomic(
            &path,
            &serde_json::to_vec_pretty(&transcript).map_err(std::io::Error::other)?,
        )?;
    }
    Ok(())
}

/// The song folder's singer.* files: the recording with the singer's voice (the first one is the song's)
fn singer_files(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .to_lowercase()
                .starts_with("singer.")
        })
        .map(|e| e.path())
        .collect()
}

/// The song folder's video.* files: a karaoke video imported as it is (the first one is the song's)
fn video_files(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .to_lowercase()
                .starts_with("video.")
        })
        .map(|e| e.path())
        .collect()
}

/// The song's imported video, if it has one
pub fn video_path(song_id: &str) -> Option<PathBuf> {
    video_files(&paths().songs.join(song_id)).into_iter().next()
}

fn read_json(path: &Path) -> Result<Dict, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    match serde_json::from_str::<Value>(&text).map_err(|e| e.to_string())? {
        Value::Object(map) => Ok(map),
        _ => Err("not a JSON object".into()),
    }
}

fn read_song(path: &Path) -> Result<Song, String> {
    read_json(path).map(Song::from_dict)
}

/// Every song as the library list shows it (song.json plus the flags found in its folder), kept in memory. The folders
/// are read once, the first time the list is needed; after that the list is answered from here and every write to a song
/// goes through `refresh_entry`, which reads that one folder again. So a change made to the files by anything but this
/// process is not seen until the app restarts.
struct Library {
    songs: std::collections::BTreeMap<String, Song>,
}

impl Library {
    fn load() -> Library {
        let mut songs = std::collections::BTreeMap::new();
        if let Ok(entries) = std::fs::read_dir(&paths().songs) {
            for entry in entries.flatten() {
                if let Some(song) = listed_song(&entry.path()) {
                    songs.insert(file_name(&entry.path()), song);
                }
            }
        }
        Library { songs }
    }

    /// The songs whose title or artist contains `search` (all when none), by title
    fn search(&self, search: Option<&str>) -> Vec<Song> {
        let needle = search.filter(|s| !s.is_empty()).map(py::lower);
        let mut found: Vec<Song> = self
            .songs
            .values()
            .filter(|song| {
                needle.as_ref().is_none_or(|s| {
                    py::lower(song.title()).contains(s.as_str())
                        || py::lower(song.artist()).contains(s.as_str())
                })
            })
            .cloned()
            .collect();
        found.sort_by_key(|s| py::lower(s.title()));
        found
    }
}

static LIBRARY: std::sync::RwLock<Option<Library>> = std::sync::RwLock::new(None);

/// A song read from its folder the way the list shows it; None when the folder holds no readable song
fn listed_song(folder: &Path) -> Option<Song> {
    let json_file = folder.join("song.json");
    if !folder.is_dir() || !json_file.exists() {
        return None;
    }
    let mut data = match read_song(&json_file) {
        Ok(d) => d,
        Err(e) => {
            log::error(&format!("Error reading {}: {}", json_file.display(), e));
            return None;
        }
    };
    let audio = audio_files(folder);
    data.has_audio = Some(!audio.is_empty());
    data.has_background = Some(existing_background_file(folder).is_some());
    data.has_singer = Some(!singer_files(folder).is_empty());
    data.has_full_audio = Some(!full_audio_files(folder).is_empty());
    data.has_transcript = Some(folder.join(TRANSCRIPT_FILE).exists());
    data.has_video = Some(!video_files(folder).is_empty());
    if let Some(first) = audio.first() {
        data.audio_filename = Some(file_name(first));
    }
    Some(data)
}

/// Read one song's folder again into the library (or drop it when it is gone). Called after anything that wrote to the
/// folder, also when that failed halfway. Does nothing while the library has not been loaded: its first load reads the
/// folders as they are by then.
fn refresh_entry(song_id: &str) {
    let mut guard = LIBRARY.write().unwrap_or_else(|e| e.into_inner());
    let Some(library) = guard.as_mut() else {
        return;
    };
    match listed_song(&paths().songs.join(song_id)) {
        Some(song) => library.songs.insert(song_id.to_string(), song),
        None => library.songs.remove(song_id),
    };
}

/// Refreshes a song's entry when dropped, so every way out of a write (an early `?` too) leaves the library right
struct RefreshOnDrop(String);

impl Drop for RefreshOnDrop {
    fn drop(&mut self) {
        refresh_entry(&self.0);
    }
}

/// Writes `bytes` to a dot-prefixed temp file in the same directory, flushes it to disk, and renames it into place
/// so a power outage mid-write never leaves a truncated file (nor a temp file matching `audio.*`, `singer.*`, or `*.json`).
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_file_name(format!(".{}.tmp", file_name(path)));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn write_text(path: &Path, text: &str) -> std::io::Result<()> {
    write_atomic(path, &py::text_file_bytes(text))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn list_songs(search: Option<&str>) -> Vec<Song> {
    ensure_dirs();
    {
        let guard = LIBRARY.read().unwrap_or_else(|e| e.into_inner());
        if let Some(library) = guard.as_ref() {
            return library.search(search);
        }
    }
    let mut guard = LIBRARY.write().unwrap_or_else(|e| e.into_inner());
    guard.get_or_insert_with(Library::load).search(search)
}

/// Returns `(ai_review_status, ai_review_summary)` for `song_id` from the in-memory `LIBRARY` cache without
/// touching disk when the cache is loaded. Falls back to `get_song` only if `LIBRARY` has not been loaded yet
/// (for example, in isolated unit tests).
pub fn cached_ai_review(song_id: &str) -> Option<(Option<String>, Option<String>)> {
    {
        let guard = LIBRARY.read().unwrap_or_else(|e| e.into_inner());
        if let Some(library) = guard.as_ref() {
            return library
                .songs
                .get(song_id)
                .map(|s| (s.ai_review_status.clone(), s.ai_review_summary.clone()));
        }
    }
    get_song(song_id).map(|s| (s.ai_review_status, s.ai_review_summary))
}

pub fn get_song(song_id: &str) -> Option<Song> {
    ensure_dirs();
    let folder = paths().songs.join(song_id);
    let json_file = folder.join("song.json");
    if !json_file.exists() {
        return None;
    }
    match read_song(&json_file) {
        Ok(mut data) => {
            let audio = audio_files(&folder);
            data.has_audio = Some(!audio.is_empty());
            data.has_background = Some(existing_background_file(&folder).is_some());
            let singer = singer_files(&folder);
            data.has_singer = Some(!singer.is_empty());
            let full = full_audio_files(&folder);
            data.has_full_audio = Some(!full.is_empty());
            if let Some(first) = full.first() {
                data.full_audio_path = Some(first.to_string_lossy().into_owned());
            }
            data.has_transcript = Some(folder.join(TRANSCRIPT_FILE).exists());
            let video = video_files(&folder);
            data.has_video = Some(!video.is_empty());
            if let Some(first) = video.first() {
                data.video_path = Some(first.to_string_lossy().into_owned());
            }
            if let Some(first) = singer.first() {
                data.singer_path = Some(first.to_string_lossy().into_owned());
            }
            if let Some(first) = audio.first() {
                data.audio_filename = Some(file_name(first));
                data.audio_path = Some(first.to_string_lossy().into_owned());
            }
            if let Some(first) = pitched_audio_files(&folder).first() {
                data.pitched_audio_path = Some(first.to_string_lossy().into_owned());
            }
            if let Some(first) = pitched_video_files(&folder).first() {
                data.pitched_video_path = Some(first.to_string_lossy().into_owned());
            }
            Some(data)
        }
        Err(e) => {
            log::error(&format!("Error loading song {}: {}", song_id, e));
            None
        }
    }
}

/// Held while a song.json is read and written back, so the background tempo detection and a save from the studio
/// cannot overwrite each other's change.
static SONG_FILE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn song_file_lock() -> std::sync::MutexGuard<'static, ()> {
    SONG_FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Set the song's tempo (`None` = no tempo), replacing whatever is there: the user's correction. False when there is no
/// such song.
pub fn set_bpm(song_id: &str, bpm: Option<f64>) -> std::io::Result<bool> {
    update_bpm(song_id, bpm, true)
}

/// Store a detected tempo (`None` = none could be found) only if the song has no `bpm` yet, so a correction made while the
/// detection ran is kept. True when it was stored.
pub fn set_bpm_if_absent(song_id: &str, bpm: Option<f64>) -> std::io::Result<bool> {
    update_bpm(song_id, bpm, false)
}

fn update_bpm(song_id: &str, bpm: Option<f64>, overwrite: bool) -> std::io::Result<bool> {
    let json_file = paths().songs.join(song_id).join("song.json");
    let _guard = song_file_lock();
    let _refresh = RefreshOnDrop(song_id.to_string());
    let Ok(mut data) = read_song(&json_file) else {
        return Ok(false);
    };
    if !overwrite && !data.bpm.is_not_detected() {
        return Ok(false);
    }
    data.bpm = Bpm::known(bpm);
    write_text(&json_file, &py::json_pretty(&data.to_value()))?;
    Ok(true)
}

/// Persist the song's karaoke pitch profile (uniform or multi-part), bump `updated_at` so players bust cached
/// audio/video URLs, and return the refreshed song.
pub fn set_pitch_profile(
    song_id: &str,
    profile: &[crate::pitch::PitchPoint],
) -> std::io::Result<Option<Song>> {
    let json_file = paths().songs.join(song_id).join("song.json");
    {
        let _guard = song_file_lock();
        let _refresh = RefreshOnDrop(song_id.to_string());
        let Ok(mut data) = read_song(&json_file) else {
            return Ok(None);
        };
        data.set_pitch_profile(profile);
        data.updated_at = Some(py::time_now());
        write_text(&json_file, &py::json_pretty(&data.to_value()))?;
    }
    Ok(get_song(song_id))
}

/// Persist a uniform karaoke pitch shift in semitones (`0` removes the field), bump `updated_at`, and return the song.
pub fn set_pitch_semitones(song_id: &str, semitones: i32) -> std::io::Result<Option<Song>> {
    set_pitch_profile(song_id, &crate::pitch::uniform_profile(semitones))
}

/// Clear temporary AI review metadata once the user approves the song, returning the refreshed song.
pub fn approve_song_review(song_id: &str) -> std::io::Result<Option<Song>> {
    set_ai_review(song_id, None, None)
}

/// Update or clear temporary AI review status/summary in `song.json` and return the refreshed song.
pub fn set_ai_review(
    song_id: &str,
    status: Option<String>,
    summary: Option<String>,
) -> std::io::Result<Option<Song>> {
    let json_file = paths().songs.join(song_id).join("song.json");
    {
        let _guard = song_file_lock();
        let _refresh = RefreshOnDrop(song_id.to_string());
        let Ok(mut data) = read_song(&json_file) else {
            return Ok(None);
        };
        data.ai_review_status = status.filter(|s| !s.trim().is_empty());
        data.ai_review_summary = summary.filter(|s| !s.trim().is_empty());
        if data.ai_review_status.is_none() {
            data.ai_review_details = None;
        }
        data.updated_at = Some(py::time_now());
        write_text(&json_file, &py::json_pretty(&data.to_value()))?;
    }
    Ok(get_song(song_id))
}

/// Input for appending a new hida (audience question + answer) onto an existing song.
#[derive(Clone, Debug, Default)]
pub struct NewHidaInput {
    pub question: Option<String>,
    pub answer: Option<String>,
    pub difficulty: Option<String>,
    pub question_image: Option<Vec<u8>>,
    pub answer_image: Option<Vec<u8>>,
    pub answer_image_mode: Option<String>,
}

/// Input for updating an existing hida on a song. `None` fields are left untouched.
#[derive(Clone, Debug, Default)]
pub struct UpdateHidaInput {
    pub question: Option<String>,
    pub answer: Option<String>,
    pub difficulty: Option<String>,
    pub question_image: Option<Vec<u8>>,
    pub answer_image: Option<Vec<u8>>,
    pub clear_question_image: bool,
    pub clear_answer_image: bool,
    pub answer_image_mode: Option<String>,
}

static HIDA_ID_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_hida_id() -> String {
    let stamp = (py::time_now() * 1000.0) as u64;
    let seq = HIDA_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("h-{}-{}", stamp, seq)
}

fn validate_hida_difficulty(diff: Option<String>) -> Result<Option<String>, String> {
    match diff.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some("easy") => Ok(Some("easy".into())),
        Some("hard") => Ok(Some("hard".into())),
        Some(other) => Err(format!(
            "Invalid hida difficulty '{}': expected 'easy' or 'hard'",
            other
        )),
    }
}

fn validate_answer_image_mode(mode: Option<String>) -> Result<Option<String>, String> {
    match mode.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some("reuse") => Ok(Some("reuse".into())),
        Some("custom") => Ok(Some("custom".into())),
        Some("none") => Ok(Some("none".into())),
        Some(other) => Err(format!(
            "Invalid answer_image_mode '{}': expected 'reuse', 'custom', or 'none'",
            other
        )),
    }
}

fn validate_hida_image(bytes: &[u8]) -> Result<&'static str, String> {
    if bytes.is_empty() {
        return Err("Hida image file is empty".into());
    }
    background::image_dimensions(bytes)
        .map_err(|e| format!("Invalid hida image (PNG or JPEG required): {}", e))?;
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Ok(".png")
    } else {
        Ok(".jpg")
    }
}

fn build_hida_image_filename(hida_id: &str, is_answer: bool, ext: &str) -> String {
    let safe_id: String = hida_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let safe_id = if safe_id.is_empty() {
        "hida".to_string()
    } else {
        safe_id
    };
    let stamp = (py::time_now() * 1000.0) as u64;
    let seq = HIDA_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!(
        "hida-{}-{}-{}-{}{}",
        safe_id,
        if is_answer { "a" } else { "q" },
        stamp,
        seq,
        ext
    )
}

/// Append a new hida to an existing song atomically under `SONG_FILE_LOCK`.
/// Returns `Ok(None)` when the song does not exist.
pub fn add_hida(song_id: &str, input: NewHidaInput) -> Result<Option<(Hida, Song)>, String> {
    let difficulty = validate_hida_difficulty(input.difficulty)?.or_else(|| Some("easy".into()));
    let mut answer_image_mode = validate_answer_image_mode(input.answer_image_mode)?;
    let question = input
        .question
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let answer = input
        .answer
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if question.is_none() && input.question_image.is_none() {
        return Err("Hida requires at least question text or a question image".into());
    }
    let q_ext = match input.question_image.as_deref() {
        Some(bytes) => Some(validate_hida_image(bytes)?),
        None => None,
    };
    let a_ext = match input.answer_image.as_deref() {
        Some(bytes) => Some(validate_hida_image(bytes)?),
        None => None,
    };
    if a_ext.is_some() && answer_image_mode.is_none() {
        answer_image_mode = Some("custom".into());
    }

    let json_file = paths().songs.join(song_id).join("song.json");
    let created = {
        let _guard = song_file_lock();
        let _refresh = RefreshOnDrop(song_id.to_string());
        let Ok(mut data) = read_song(&json_file) else {
            return Ok(None);
        };
        let id = next_hida_id();
        let mut hida = Hida {
            id: id.clone(),
            difficulty,
            question,
            answer,
            question_image: None,
            answer_image: None,
            answer_image_mode,
            extra: Default::default(),
        };
        if let (Some(bytes), Some(ext)) = (input.question_image.as_deref(), q_ext) {
            let filename = build_hida_image_filename(&id, false, ext);
            save_hida_image(song_id, &filename, bytes).map_err(|e| e.to_string())?;
            hida.question_image = Some(filename);
        }
        if let (Some(bytes), Some(ext)) = (input.answer_image.as_deref(), a_ext) {
            let filename = build_hida_image_filename(&id, true, ext);
            save_hida_image(song_id, &filename, bytes).map_err(|e| e.to_string())?;
            hida.answer_image = Some(filename);
        }
        data.hidot.push(hida.clone());
        data.updated_at = Some(py::time_now());
        write_text(&json_file, &py::json_pretty(&data.to_value())).map_err(|e| e.to_string())?;
        hida
    };
    let Some(song) = get_song(song_id) else {
        return Ok(None);
    };
    Ok(Some((created, song)))
}

/// Update an existing hida on a song atomically under `SONG_FILE_LOCK`.
/// Returns `Ok(None)` when either the song or the hida ID is not found.
pub fn update_hida(
    song_id: &str,
    hida_id: &str,
    input: UpdateHidaInput,
) -> Result<Option<(Hida, Song)>, String> {
    let difficulty = validate_hida_difficulty(input.difficulty)?;
    let answer_image_mode = validate_answer_image_mode(input.answer_image_mode)?;
    let q_ext = match input.question_image.as_deref() {
        Some(bytes) => Some(validate_hida_image(bytes)?),
        None => None,
    };
    let a_ext = match input.answer_image.as_deref() {
        Some(bytes) => Some(validate_hida_image(bytes)?),
        None => None,
    };

    let json_file = paths().songs.join(song_id).join("song.json");
    let updated = {
        let _guard = song_file_lock();
        let _refresh = RefreshOnDrop(song_id.to_string());
        let Ok(mut data) = read_song(&json_file) else {
            return Ok(None);
        };
        let Some(hida) = data.hidot.iter_mut().find(|h| h.id == hida_id) else {
            return Ok(None);
        };
        if let Some(q) = input.question {
            let t = q.trim().to_string();
            hida.question = (!t.is_empty()).then_some(t);
        }
        if let Some(a) = input.answer {
            let t = a.trim().to_string();
            hida.answer = (!t.is_empty()).then_some(t);
        }
        if let Some(d) = difficulty {
            hida.difficulty = Some(d);
        }
        if input.clear_question_image {
            hida.question_image = None;
        }
        if let (Some(bytes), Some(ext)) = (input.question_image.as_deref(), q_ext) {
            let filename = build_hida_image_filename(hida_id, false, ext);
            save_hida_image(song_id, &filename, bytes).map_err(|e| e.to_string())?;
            hida.question_image = Some(filename);
        }
        if input.clear_answer_image {
            hida.answer_image = None;
        }
        if let (Some(bytes), Some(ext)) = (input.answer_image.as_deref(), a_ext) {
            let filename = build_hida_image_filename(hida_id, true, ext);
            save_hida_image(song_id, &filename, bytes).map_err(|e| e.to_string())?;
            hida.answer_image = Some(filename);
            if answer_image_mode.is_none() {
                hida.answer_image_mode = Some("custom".into());
            }
        }
        if let Some(mode) = answer_image_mode {
            hida.answer_image_mode = Some(mode);
        }
        let result = hida.clone();
        data.updated_at = Some(py::time_now());
        write_text(&json_file, &py::json_pretty(&data.to_value())).map_err(|e| e.to_string())?;
        cleanup_unused_hida_images(song_id, &data.hidot);
        result
    };
    let Some(song) = get_song(song_id) else {
        return Ok(None);
    };
    Ok(Some((updated, song)))
}

/// Delete a hida from a song atomically under `SONG_FILE_LOCK`, removing orphaned hida images.
/// Returns `Ok(None)` when the song or hida ID does not exist.
pub fn delete_hida(song_id: &str, hida_id: &str) -> Result<Option<Song>, String> {
    let json_file = paths().songs.join(song_id).join("song.json");
    {
        let _guard = song_file_lock();
        let _refresh = RefreshOnDrop(song_id.to_string());
        let Ok(mut data) = read_song(&json_file) else {
            return Ok(None);
        };
        let before = data.hidot.len();
        data.hidot.retain(|h| h.id != hida_id);
        if data.hidot.len() == before {
            return Ok(None);
        }
        data.updated_at = Some(py::time_now());
        write_text(&json_file, &py::json_pretty(&data.to_value())).map_err(|e| e.to_string())?;
        cleanup_unused_hida_images(song_id, &data.hidot);
    }
    Ok(get_song(song_id))
}

/// Find an existing song in the library matching this title and artist (case-insensitive).
pub fn find_song_by(title: &str, artist: &str) -> Option<Song> {
    let same = |a: &str, b: &str| py::lower(a.trim()) == py::lower(b.trim());
    list_songs(None)
        .into_iter()
        .find(|s| same(s.title(), title) && same(s.artist(), artist))
}

/// Does the library have a song with this title by this artist (the same name by another artist does not count)?
pub fn has_song_by(title: &str, artist: &str) -> bool {
    find_song_by(title, artist).is_some()
}

pub fn duplicate_song_message(title: &str) -> String {
    format!(
        "כבר יש שיר בשם \"{}\" מאת אותו אמן בספרייה. בחר שם אחר.",
        title
    )
}

/// The id for a new song titled `title`: its slug, or `slug-2`, `slug-3`... when that folder is taken, so a song with the
/// same title as another (by another artist) never takes over the older one's files.
fn unused_song_id(title: &str) -> String {
    let base = slugify(title);
    let taken = |id: &str| paths().songs.join(id).join("song.json").exists();
    if !taken(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{}-{}", base, n))
        .find(|id| !taken(id))
        .unwrap()
}

/// Save or update a song; returns the stored dict (with the audio fields when audio was given). `singer` is the recording
/// with the singer's voice, kept next to the karaoke audio so the words can be timed from it later.
///
/// `bpm` is not part of what the studio sends: a song saved without one keeps the tempo it has, except when new audio
/// comes with it (the old tempo belongs to the old recording, so it is dropped and detected again).
pub fn save_song(
    mut song: Song,
    audio: Option<(&[u8], &str)>,
    singer: Option<(&[u8], &str)>,
) -> std::io::Result<Song> {
    ensure_dirs();
    let _guard = song_file_lock();
    if song.id.is_empty() {
        song.id = unused_song_id(song.title.as_deref().unwrap_or("untitled"));
    }
    let song_id = song.id.clone();
    let _refresh = RefreshOnDrop(song_id.clone());

    // Duration covers the verses (3 s after the last one ends)
    if !song.verses.is_empty() {
        let max_end = song
            .verses
            .iter()
            .map(verse_end)
            .fold(f64::NEG_INFINITY, f64::max);
        if song.duration.is_none_or(|d| d == 0.0 || d < max_end) {
            song.duration = Some(py::round_to(max_end + 3.0, 1));
        }
    }

    let folder = paths().songs.join(&song_id);
    std::fs::create_dir_all(&folder)?;

    // Preserve fields the Studio autosave does not send (tempo when audio is unchanged, and unapproved AI review badge).
    let new_audio = audio.is_some_and(|(b, _)| !b.is_empty());
    let old_song = read_song(&folder.join("song.json")).ok();
    if song.bpm.is_not_detected() && !new_audio {
        if let Some(old) = old_song.as_ref() {
            song.bpm = old.bpm;
        }
    }
    if song.ai_review_status.is_none() {
        if let Some(old) = old_song.as_ref() {
            if old.ai_review_status.is_some() {
                song.ai_review_status = old.ai_review_status.clone();
                if song.ai_review_summary.is_none() {
                    song.ai_review_summary = old.ai_review_summary.clone();
                }
                if song.ai_review_details.is_none() {
                    song.ai_review_details = old.ai_review_details.clone();
                }
            }
        }
    } else if song.ai_review_details.is_none() {
        if let Some(old) = old_song.as_ref() {
            song.ai_review_details = old.ai_review_details.clone();
        }
    }

    // Normalize pitch_semitones / pitch_segments into canonical storage form
    song.normalize_pitch();

    // An imported karaoke video turned into a regular song: the video and its mark go
    if song.convert_from_video.take().unwrap_or(false) {
        song.source = None;
        for old in video_files(&folder) {
            let _ = std::fs::remove_file(old);
        }
        for old in pitched_video_files(&folder) {
            let _ = std::fs::remove_file(old);
        }
    }

    if let Some((bytes, ext)) = audio.filter(|(b, _)| !b.is_empty()) {
        let target = folder.join(format!("audio{}", ext));
        write_atomic(&target, bytes)?;
        for old in audio_files(&folder) {
            if old != target {
                let _ = std::fs::remove_file(old);
            }
        }
        song.has_audio = Some(true);
        song.audio_filename = Some(file_name(&target));
        song.audio_path = Some(target.to_string_lossy().into_owned());
    } else {
        let existing = audio_files(&folder);
        song.has_audio = Some(!existing.is_empty());
        if let Some(first) = existing.first() {
            song.audio_filename = Some(file_name(first));
            song.audio_path = Some(first.to_string_lossy().into_owned());
        }
    }

    if let Some((bytes, ext)) = singer.filter(|(b, _)| !b.is_empty()) {
        let target = folder.join(format!("singer{}", ext));
        write_atomic(&target, bytes)?;
        for old in singer_files(&folder) {
            if old != target {
                let _ = std::fs::remove_file(old);
            }
        }
    }
    // Older studios sent `drop_singer` when the singer version was not kept; it is always kept now
    song.extra.remove("drop_singer");
    song.has_singer = Some(!singer_files(&folder).is_empty());
    song.has_full_audio = Some(!full_audio_files(&folder).is_empty());
    let video = video_files(&folder);
    song.has_video = Some(!video.is_empty());
    if let Some(first) = video.first() {
        song.video_path = Some(first.to_string_lossy().into_owned());
    }
    if let Some(first) = pitched_audio_files(&folder).first() {
        song.pitched_audio_path = Some(first.to_string_lossy().into_owned());
    }
    if let Some(first) = pitched_video_files(&folder).first() {
        song.pitched_video_path = Some(first.to_string_lossy().into_owned());
    }

    song.updated_at = Some(py::time_now());
    cleanup_unused_hida_images(&song_id, &song.hidot);
    write_text(
        &folder.join("song.json"),
        &py::json_pretty(&song.to_value()),
    )?;
    if song.source.as_deref() == Some("video") {
        // A video shown as it is has no lyrics of its own
        let _ = std::fs::remove_file(folder.join("lyrics.lrc"));
    } else {
        let lrc = generate_lrc(&song.verses, song.title(), song.artist());
        write_text(&folder.join("lyrics.lrc"), &lrc)?;
    }
    crate::live_events::publish(crate::live_events::LiveEvent::SongsChanged {
        song_id: Some(song.id.clone()),
        reason: "song_saved".into(),
    });
    Ok(song)
}

/// Remove any saved karaoke `audio.*` files for `song_id` (e.g., when switching to vocal-removal mode before
/// vocal removal has produced a new instrumental).
pub fn delete_audio(song_id: &str) -> std::io::Result<()> {
    let _guard = song_file_lock();
    let _refresh = RefreshOnDrop(song_id.to_string());
    let folder = paths().songs.join(song_id);
    for old in audio_files(&folder) {
        let _ = std::fs::remove_file(old);
    }
    Ok(())
}

/// How to update a song's optional sidecar file (`background.*` or `transcript.json`) after saving `song.json`.
pub enum SidecarUpdate<T> {
    Keep,
    Save(T),
    Delete,
}

/// Post-save sidecar, pitch-sync, and BPM options shared by Studio saves (`server.rs`) and AI agent saves (`song_agent.rs`).
pub struct FinalizeSavedSong<'a> {
    pub old_pitch: Vec<crate::pitch::PitchPoint>,
    pub audio_written: bool,
    pub background: SidecarUpdate<&'a [u8]>,
    pub transcript: SidecarUpdate<&'a Value>,
    pub transcript_shift_cut_from: f64,
}

/// Applies the shared post-save invariants for a song:
/// 1. Regenerates or cleans up pitched audio/video whenever pitch or audio changed.
/// 2. Persists or removes `background.*` and `transcript.json` (and applies any cut shift).
/// 3. Refreshes `has_audio`, `has_background`, and `has_transcript` from disk.
/// 4. Enqueues background BPM detection if the song has audio and no tempo yet.
pub fn finalize_saved_song(saved: &mut Song, opts: FinalizeSavedSong<'_>) -> std::io::Result<()> {
    let new_pitch = saved.pitch_profile();
    let has_shift = crate::pitch::has_shift(&new_pitch);
    let needs_pitch_sync = if !has_shift {
        crate::pitch::has_shift(&opts.old_pitch)
            || saved.pitched_audio_path.is_some()
            || saved.pitched_video_path.is_some()
    } else {
        opts.audio_written
            || opts.old_pitch != new_pitch
            || (saved.is_video() && saved.pitched_video_path.is_none())
            || (!saved.is_video() && saved.has_audio() && saved.pitched_audio_path.is_none())
    };
    if needs_pitch_sync {
        crate::pitch::sync_song_media_profile(&saved.id, &new_pitch)
            .map_err(std::io::Error::other)?;
        if let Some(refreshed) = get_song(&saved.id) {
            *saved = refreshed;
        }
    }
    match opts.background {
        SidecarUpdate::Save(bytes) => save_background(&saved.id, bytes)?,
        SidecarUpdate::Delete => delete_background(&saved.id)?,
        SidecarUpdate::Keep => {}
    }
    match opts.transcript {
        SidecarUpdate::Save(t) => save_transcript(&saved.id, t)?,
        SidecarUpdate::Delete => delete_transcript(&saved.id)?,
        SidecarUpdate::Keep => {}
    }
    if opts.transcript_shift_cut_from > 0.0 {
        // The heard times are moved onto the karaoke timeline, which now starts later
        shift_transcript(&saved.id, -opts.transcript_shift_cut_from)?;
    }
    saved.has_background = Some(background_path(&saved.id).exists());
    saved.has_transcript = Some(transcript_path(&saved.id).exists());
    // A song with sound and no tempo yet (a new song, or new audio) gets it in the background; the page polls for it
    if saved.bpm.is_not_detected() && saved.has_audio() {
        crate::bpm::enqueue(&saved.id);
    }
    Ok(())
}

/// Add a karaoke video as a song of its own: the file is stored as it is. Fails if the library already has a song with this
/// title and artist; a song with the same title by another artist gets an id of its own.
pub fn import_video_song(
    title: &str,
    artist: &str,
    youtube_url: &str,
    duration: f64,
    bpm: Option<f64>,
    video: &Path,
) -> Result<Song, String> {
    ensure_dirs();
    let _guard = song_file_lock();
    if has_song_by(title, artist) {
        return Err(duplicate_song_message(title));
    }
    let id = unused_song_id(title);
    let _refresh = RefreshOnDrop(id.clone());
    let folder = paths().songs.join(&id);
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let ext = video
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_else(|| ".mp4".into());
    let target = folder.join(format!("video{}", ext));
    if std::fs::rename(video, &target).is_err() {
        // Another disk (the download folder is a temporary one)
        std::fs::copy(video, &target).map_err(|e| e.to_string())?;
    }
    let song = Song {
        id: id.clone(),
        title: Some(title.to_string()),
        artist: Some(artist.to_string()),
        source: Some("video".into()),
        duration: Some(py::round_to(duration, 1)),
        bpm: Bpm::known(bpm),
        youtube_url: (!youtube_url.is_empty()).then(|| youtube_url.to_string()),
        updated_at: Some(py::time_now()),
        ..Song::default()
    };
    write_text(
        &folder.join("song.json"),
        &py::json_pretty(&song.to_value()),
    )
    .map_err(|e| e.to_string())?;
    get_song(&id).ok_or_else(|| "השמירה נכשלה".to_string())
}

pub fn delete_song(song_id: &str) -> bool {
    let folder = paths().songs.join(song_id);
    let _refresh = RefreshOnDrop(song_id.to_string());
    folder.is_dir() && std::fs::remove_dir_all(&folder).is_ok()
}

pub fn lrc_path(song_id: &str) -> PathBuf {
    paths().songs.join(song_id).join("lyrics.lrc")
}

fn created_at(p: &Dict) -> f64 {
    p.get("created_at").and_then(py::float).unwrap_or(0.0)
}

pub fn list_performances() -> Vec<Dict> {
    ensure_dirs();
    let mut list = Vec::new();
    let Ok(entries) = std::fs::read_dir(&paths().performances) else {
        return list;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") || !path.is_file() {
            continue;
        }
        match read_json(&path) {
            Ok(d) => list.push(d),
            Err(e) => log::error(&format!(
                "Error loading performance {}: {}",
                path.display(),
                e
            )),
        }
    }
    // Newest first; a stable sort keeps the folder order for equal times, as Python's sort(reverse=True) does
    list.sort_by(|a, b| {
        created_at(b)
            .partial_cmp(&created_at(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    list
}

/// A performance with its songs' full details ("songs") and their total length.
pub fn get_performance(perf_id: &str) -> Option<Dict> {
    ensure_dirs();
    let file = paths().performances.join(format!("{}.json", perf_id));
    if !file.exists() {
        return None;
    }
    let mut data = match read_json(&file) {
        Ok(d) => d,
        Err(e) => {
            log::error(&format!("Error loading performance {}: {}", perf_id, e));
            return None;
        }
    };
    let mut songs = Vec::new();
    let mut total = 0.0;
    if let Some(Value::Array(items)) = data.get("items") {
        for item in items {
            if item.get("type").and_then(Value::as_str) == Some("song") {
                let Some(id) = item.get("song_id").and_then(Value::as_str) else {
                    continue;
                };
                if let Some(song) = get_song(id) {
                    total += song.duration.unwrap_or(0.0);
                    songs.push(song.to_value());
                }
            }
        }
    } else if let Some(Value::Array(ids)) = data.get("song_ids") {
        for id in ids {
            let Some(id) = id.as_str() else { continue };
            if let Some(song) = get_song(id) {
                total += song.duration.unwrap_or(0.0);
                songs.push(song.to_value());
            }
        }
    }
    data.insert("songs".into(), Value::Array(songs));
    data.insert("total_duration".into(), json!(total));
    Some(data)
}

/// A performance without an id is a new one (the page saves by itself, so it must never take over the file of
/// an older performance with the same title): `base`, or `base-2`, `base-3`... when that file exists.
fn unused_performance_id(base: &str) -> String {
    let taken = |id: &str| paths().performances.join(format!("{}.json", id)).exists();
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{}-{}", base, n))
        .find(|id| !taken(id))
        .unwrap()
}

pub fn save_performance(mut perf: Dict) -> std::io::Result<Dict> {
    ensure_dirs();
    let perf_id = match perf.get("id") {
        v if py::truthy(v) => match v.unwrap() {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        },
        _ => unused_performance_id(&slugify(py::get_str(&perf, "title", "performance"))),
    };
    perf.insert("id".into(), json!(perf_id));
    // Keep `song_ids` synchronized with `items` when `items` is provided (backward compatibility)
    if let Some(Value::Array(items)) = perf.get("items") {
        let ids: Vec<Value> = items
            .iter()
            .filter(|it| it.get("type").and_then(Value::as_str) == Some("song"))
            .filter_map(|it| it.get("song_id").and_then(Value::as_str))
            .map(|id| json!(id))
            .collect();
        perf.insert("song_ids".into(), Value::Array(ids));
    }
    if !py::truthy(perf.get("created_at")) {
        perf.insert("created_at".into(), json!(py::time_now()));
    }
    perf.insert("updated_at".into(), json!(py::time_now()));
    write_text(
        &paths().performances.join(format!("{}.json", perf_id)),
        &py::json_pretty(&Value::Object(perf.clone())),
    )?;
    Ok(get_performance(&perf_id).unwrap_or(perf))
}

pub fn delete_performance(perf_id: &str) -> bool {
    let file = paths().performances.join(format!("{}.json", perf_id));
    file.exists() && std::fs::remove_file(&file).is_ok()
}

/// The songs of a performance dict (as returned by get_performance).
pub fn performance_songs(perf: &Dict) -> Vec<Song> {
    match perf.get("songs") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_object().cloned())
            .map(Song::from_dict)
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_match_python() {
        assert_eq!(slugify("עוד לא תמו כל פלאייך"), "עוד-לא-תמו-כל-פלאייך");
        assert_eq!(slugify("Stand By Me!"), "stand-by-me");
        assert_eq!(slugify("  Hello__World  x "), "hello-world-x");
        assert_eq!(slugify("A - B"), "a---b");
    }

    #[test]
    fn lrc_times_match_python() {
        assert_eq!(format_lrc_time(1.5), "[00:01.50]");
        assert_eq!(format_lrc_time(75.125), "[01:15.12]");
        assert_eq!(format_lrc_time(0.0), "[00:00.00]");
    }

    fn library_of(dir: &Path, songs: &[(&str, &str, &str)]) -> Library {
        for (id, title, artist) in songs {
            let folder = dir.join(id);
            std::fs::create_dir_all(&folder).unwrap();
            let json = json!({"title": title, "artist": artist}).to_string();
            std::fs::write(folder.join("song.json"), json).unwrap();
        }
        let mut library = Library {
            songs: Default::default(),
        };
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            if let Some(song) = listed_song(&entry.path()) {
                library.songs.insert(file_name(&entry.path()), song);
            }
        }
        library
    }

    #[test]
    fn library_search_finds_by_title_or_artist_sorted_by_title() {
        let dir = std::env::temp_dir().join(format!("sing-library-test-{}", std::process::id()));
        let library = library_of(
            &dir,
            &[
                ("b", "Stand By Me", "Ben E. King"),
                ("a", "Hello", "Adele"),
                ("c", "King of Kings", "Someone"),
            ],
        );
        let titles = |s: Option<&str>| -> Vec<String> {
            library
                .search(s)
                .iter()
                .map(|x| x.title().to_string())
                .collect()
        };
        assert_eq!(titles(None), ["Hello", "King of Kings", "Stand By Me"]);
        assert_eq!(titles(Some("KING")), ["King of Kings", "Stand By Me"]);
        assert_eq!(titles(Some("adele")), ["Hello"]);
        assert!(titles(Some("zzz")).is_empty());
        assert_eq!(library.songs["a"].has_audio, Some(false));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_atomic_replaces_file_without_leaving_temp() {
        let dir = std::env::temp_dir().join(format!("sing-atomic-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("song.json");
        write_atomic(&target, b"first").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"first");
        write_atomic(&target, b"second version").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"second version");
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| file_name(&e.path()))
            .collect();
        assert_eq!(names, vec!["song.json"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remove_background_files_cleans_jpg_and_png() {
        let dir = std::env::temp_dir().join(format!("sing-bg-remove-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!remove_background_files(&dir).unwrap());
        std::fs::write(dir.join(BACKGROUND_FILE_JPG), b"jpg").unwrap();
        std::fs::write(dir.join(BACKGROUND_FILE), b"png").unwrap();
        assert!(existing_background_file(&dir).is_some());
        assert!(remove_background_files(&dir).unwrap());
        assert!(existing_background_file(&dir).is_none());
        assert!(!remove_background_files(&dir).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cached_ai_review_reads_from_loaded_library_cache_without_disk() {
        let mut songs = std::collections::BTreeMap::new();
        songs.insert(
            "cached-only-song".to_string(),
            Song {
                id: "cached-only-song".into(),
                ai_review_status: Some("needs_review".into()),
                ai_review_summary: Some("מוכן לבדיקה".into()),
                ..Song::default()
            },
        );
        songs.insert(
            "approved-cached-song".to_string(),
            Song {
                id: "approved-cached-song".into(),
                ai_review_status: None,
                ai_review_summary: None,
                ..Song::default()
            },
        );

        let prev = {
            let mut guard = LIBRARY.write().unwrap_or_else(|e| e.into_inner());
            guard.replace(Library { songs })
        };
        let review = cached_ai_review("cached-only-song");
        let approved = cached_ai_review("approved-cached-song");
        let missing = cached_ai_review("does-not-exist-anywhere");
        {
            let mut guard = LIBRARY.write().unwrap_or_else(|e| e.into_inner());
            *guard = prev;
        }

        assert_eq!(
            review,
            Some((Some("needs_review".into()), Some("מוכן לבדיקה".into())))
        );
        assert_eq!(approved, Some((None, None)));
        assert_eq!(missing, None);
    }
}
