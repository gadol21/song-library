//! Each song's tempo (`bpm` in song.json): detected from its audio once, in the background, then just read.
//!
//! A song saved from the studio is queued after saving, songs of earlier versions are queued at startup, and an imported
//! video is measured by the import itself. One worker thread goes through the queue, one song at a time (decoding and
//! analysing a song takes a few seconds and a library can hold hundreds), so nothing waits for it. `bpm` is null when
//! no beat was found or the song has no sound; the user can correct either (`storage::set_bpm`).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use serde_json::Value;

use crate::{audio, log, storage, sync};

struct Queue {
    ids: VecDeque<String>,
    running: bool,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue {
    ids: VecDeque::new(),
    running: false,
});

/// Tempo of a recording (an audio file, or the video of an imported karaoke video), rounded to 0.1; None when it has no
/// clear beat or cannot be read.
pub fn detect(path: &Path) -> Option<f64> {
    let pcm = audio::decode(path).ok()?;
    sync::estimate_bpm(&sync::mono_16k(&pcm)).map(|b| (b * 10.0).round() / 10.0)
}

/// The file a song's tempo is read from: its karaoke audio, or for an imported video its sound.
fn source_of(song: &crate::py::Dict) -> Option<PathBuf> {
    song.get("audio_path")
        .or_else(|| song.get("video_path"))
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.exists())
}

/// Queue a song for tempo detection (nothing happens when it has a `bpm` already, or is queued).
pub fn enqueue(song_id: &str) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if queue.ids.iter().any(|id| id == song_id) {
        return;
    }
    queue.ids.push_back(song_id.to_string());
    if !queue.running {
        queue.running = true;
        if std::thread::Builder::new()
            .name("bpm".into())
            .spawn(work)
            .is_err()
        {
            queue.running = false;
        }
    }
}

/// Queue every song that has sound but no `bpm` yet (the songs saved before the tempo was kept).
pub fn enqueue_missing() {
    for song in storage::list_songs(None) {
        let has_sound = song
            .get("has_audio")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || song
                .get("has_video")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        if has_sound && !song.contains_key("bpm") {
            if let Some(id) = song.get("id").and_then(Value::as_str) {
                enqueue(id);
            }
        }
    }
}

fn work() {
    loop {
        let id = {
            let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            match queue.ids.pop_front() {
                Some(id) => id,
                None => {
                    queue.running = false;
                    return;
                }
            }
        };
        process(&id);
    }
}

fn process(id: &str) {
    let Some(song) = storage::get_song(id) else {
        return;
    };
    if song.contains_key("bpm") {
        return;
    }
    let Some(path) = source_of(&song) else { return };
    let stamp = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let before: Option<SystemTime> = stamp(&path);
    let bpm = detect(&path);
    // The recording was replaced while it was measured: this result is for the old one (the save queued the song again)
    if stamp(&path) != before
        || storage::get_song(id).and_then(|s| source_of(&s)).as_deref() != Some(path.as_path())
    {
        return;
    }
    if let Err(e) = storage::set_bpm_if_absent(id, bpm) {
        log::warn(&format!("could not store the tempo of {}: {}", id, e));
    }
}
