//! The HTTP API and the web UI: the same routes, bodies and status codes as the Python app's FastAPI main.py.

use std::path::{Path, PathBuf};
use std::time::Instant;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Path as UrlPath, Query, Request};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::config::paths;
use crate::log;
use crate::py::{self, Dict};
use crate::song::Song;
use crate::{
    agent_sessions, artist_search, audio, auto_timing, background, batch_prep, csv_import,
    gemini_background, gemini_lyrics, jobs, karaoke_search, pitch, pptx, sample, slides,
    song_agent, storage, telemetry, ui_settings, video, vocal_queue, youtube,
};

/// The page and its styles
#[derive(RustEmbed)]
#[folder = "app/static"]
struct Assets;

/// The web UI's scripts, compiled from app/ts by build.rs
#[derive(RustEmbed)]
#[folder = "$OUT_DIR/js"]
struct Scripts;

/// A file served under /static: `js/...` is a compiled script, anything else is in app/static.
fn static_asset(path: &str) -> Option<rust_embed::EmbeddedFile> {
    match path.strip_prefix("js/") {
        Some(script) => Scripts::get(script),
        None => Assets::get(path),
    }
}

/// A FastAPI-style error: {"detail": message}.
pub struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail": self.1}))).into_response()
    }
}

fn bad_request(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}
fn not_found(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::NOT_FOUND, msg.into())
}
fn internal(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, msg.into())
}
fn unprocessable(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::UNPROCESSABLE_ENTITY, msg.into())
}

type ApiResult<T> = Result<T, ApiError>;

fn dict_response(d: Dict) -> Json<Value> {
    Json(Value::Object(d))
}

// ---------------------------------------------------------------- request bodies

/// A JSON object body (FastAPI answered 422 for anything else).
fn parse_body(bytes: &[u8]) -> ApiResult<Dict> {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err(unprocessable("Input should be a valid dictionary")),
        Err(e) => Err(unprocessable(format!("JSON decode error: {}", e))),
    }
}

fn required_str(body: &Dict, key: &str) -> ApiResult<String> {
    match body.get(key) {
        Some(Value::String(s)) => Ok(s.clone()),
        _ => Err(unprocessable(format!("Field required: {}", key))),
    }
}

fn optional_str(body: &Dict, key: &str) -> String {
    body.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// The text fields of a multipart form, and the first file of each of the named file fields.
struct Form {
    fields: Map<String, Value>,
    files: std::collections::HashMap<String, (String, Vec<u8>)>,
}

impl Form {
    fn text(&self, key: &str) -> String {
        self.fields
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }

    /// A file field as (bytes, extension with the dot; ".mp3" when the name has none)
    fn audio(&mut self, key: &str) -> Option<(Vec<u8>, String)> {
        self.files.remove(key).map(|(name, bytes)| {
            let ext = suffix(&name);
            (
                bytes,
                if ext.is_empty() {
                    ".mp3".to_string()
                } else {
                    ext
                },
            )
        })
    }
}

async fn read_form(mut multipart: Multipart, file_fields: &[&str]) -> ApiResult<Form> {
    let mut form = Form {
        fields: Map::new(),
        files: std::collections::HashMap::new(),
    };
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| bad_request(e.to_string()))?
    {
        let name = field.name().unwrap_or("").to_string();
        let is_file = file_fields.contains(&name.as_str()) || name.starts_with("hida_img_");
        if is_file {
            let filename = field.file_name().unwrap_or("").to_string();
            let data = field
                .bytes()
                .await
                .map_err(|e| bad_request(e.to_string()))?;
            if !filename.is_empty() && !form.files.contains_key(&name) {
                form.files.insert(name, (filename, data.to_vec()));
            }
        } else {
            let text = field.text().await.map_err(|e| bad_request(e.to_string()))?;
            form.fields.insert(name, Value::String(text));
        }
    }
    Ok(form)
}

/// Python's Path(name).suffix
fn suffix(name: &str) -> String {
    Path::new(name)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default()
}

// ---------------------------------------------------------------- songs

#[derive(Deserialize)]
struct ListQuery {
    search: Option<String>,
}

async fn list_songs(Query(q): Query<ListQuery>) -> Json<Value> {
    let songs = tokio::task::spawn_blocking(move || storage::list_songs(q.search.as_deref()))
        .await
        .unwrap_or_default();
    Json(Value::Array(songs.iter().map(Song::to_value).collect()))
}

async fn get_song(UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    tokio::task::spawn_blocking(move || storage::get_song(&id))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map(|song| Json(song.to_value()))
        .ok_or_else(|| not_found("Song not found"))
}

async fn save_song(multipart: Multipart) -> ApiResult<Json<Value>> {
    let mut form = read_form(multipart, &["audio_file", "singer_file"]).await?;
    let Some(Value::String(song_json)) = form.fields.get("song_json") else {
        return Err(unprocessable("Field required: song_json"));
    };
    let data = match serde_json::from_str::<Value>(song_json) {
        Ok(Value::Object(m)) => m,
        Ok(_) => return Err(internal("Internal Server Error")),
        Err(e) => return Err(bad_request(format!("Invalid JSON data: {}", e))),
    };
    // A new AI background comes along as base64 PNG text (the song may not exist yet, so it is stored after saving)
    let background_png = match form
        .fields
        .get("background_png")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        Some(b64) => {
            let bytes =
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64.as_bytes())
                    .map_err(|_| bad_request("Invalid background picture"))?;
            Some(
                background::normalize_image(&bytes)
                    .map(|(_, data)| data)
                    .map_err(|e| bad_request(format!("Invalid background picture: {}", e)))?,
            )
        }
        None => None,
    };
    let remove_background = form.text("remove_background") == "1";
    // The raw transcript of the last automatic timing (JSON text), stored beside the song
    let transcript = match form
        .fields
        .get("transcript_json")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        Some(text) => Some(
            serde_json::from_str::<Value>(text)
                .map_err(|e| bad_request(format!("Invalid transcript: {}", e)))?,
        ),
        None => None,
    };
    let mut audio = form.audio("audio_file");
    let mut singer = form.audio("singer_file");
    // Any newly uploaded hida images: field name is "hida_img_<hida_id>_q" or "hida_img_<hida_id>_a"
    let mut hida_images: Vec<(String, Vec<u8>)> = Vec::new();
    for (field_name, (_, bytes)) in form.files.drain() {
        if field_name.starts_with("hida_img_") && !bytes.is_empty() {
            background::image_dimensions(&bytes).map_err(|e| {
                bad_request(format!("תמונת חידה לא תקינה (נדרש PNG או JPEG): {}", e))
            })?;
            hida_images.push((field_name, bytes));
        }
    }
    let uploaded_singer_hash = singer
        .as_ref()
        .filter(|(b, _)| !b.is_empty())
        .map(|(b, _)| auto_timing::sha256_bytes(b));
    let number = |text: String| {
        text.parse::<f64>()
            .ok()
            .filter(|t| t.is_finite() && *t > 0.0)
    };
    let request = AudioRequest {
        // The singer stopped before the end of the song: cut it there (relative to the full-length audio)
        trim_to: number(form.text("trim_audio_to")),
        restore_full: form.text("restore_full_audio") == "1",
        // The user cut the start and/or the end of the audio the studio shows
        cut_from: number(form.text("cut_audio_from")).unwrap_or(0.0),
        cut_to: number(form.text("cut_audio_to")),
        // When the studio is playing the singer track (e.g. singer_only before vocal removal), cut the singer directly
        cut_target_singer: form.text("cut_target") == "singer",
    };
    let did_cut = request.cut_from > 0.0 || request.cut_to.is_some();
    let cut_from = request.cut_from;
    let cut_to = request.cut_to;
    let mut song = Song::from_dict(data);
    let is_convert = song.convert_from_video.unwrap_or(false);
    let req_song_id = (!song.id.is_empty()).then(|| song.id.clone());
    let req_title = song.title.clone().filter(|s| !s.is_empty());
    let req_artist = song.artist.clone().filter(|s| !s.is_empty());

    let res = tokio::task::spawn_blocking(move || -> std::io::Result<(Song, bool)> {
        let existing_before = if !song.id.is_empty() {
            storage::get_song(&song.id)
        } else {
            None
        };
        let existed_before = existing_before.is_some();
        let old_pitch = existing_before
            .as_ref()
            .map(Song::pitch_profile)
            .unwrap_or_else(|| pitch::uniform_profile(0));
        let singer_replaced = if transcript.is_none() && !song.id.is_empty() {
            if let Some(new_hash) = &uploaded_singer_hash {
                let old_hash = existing_before
                    .as_ref()
                    .and_then(|s| s.singer_path.as_ref())
                    .and_then(|p| auto_timing::sha256_file(Path::new(p)).ok())
                    .or_else(|| {
                        storage::read_transcript(&song.id).and_then(|t| {
                            t.get("singer_sha256")
                                .and_then(Value::as_str)
                                .map(String::from)
                        })
                    });
                old_hash.as_deref() != Some(new_hash.as_str())
            } else {
                false
            }
        } else {
            false
        };
        let plan = plan_audio(&mut song, &mut audio, &mut singer, &request)
            .map_err(std::io::Error::other)?;
        let audio_written = audio.as_ref().is_some_and(|(b, _)| !b.is_empty());
        // Attach filenames for any newly uploaded hida images before saving song.json
        let mut hida_files_to_write: Vec<(String, Vec<u8>)> = Vec::new();
        for (field_name, bytes) in hida_images {
            let Some(rest) = field_name.strip_prefix("hida_img_") else {
                continue;
            };
            let (hida_id, is_answer) = if let Some(id) = rest.strip_suffix("_q") {
                (id, false)
            } else if let Some(id) = rest.strip_suffix("_a") {
                (id, true)
            } else {
                continue;
            };
            let ext = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
                ".png"
            } else {
                ".jpg"
            };
            let safe_id: String = hida_id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if safe_id.is_empty() {
                continue;
            }
            let stamp = (py::time_now() * 1000.0) as u64;
            let filename = format!(
                "hida-{}-{}-{}{}",
                safe_id,
                if is_answer { "a" } else { "q" },
                stamp,
                ext
            );
            if let Some(h) = song.hidot.iter_mut().find(|h| h.id == hida_id) {
                if is_answer {
                    h.answer_image = Some(filename.clone());
                } else {
                    h.question_image = Some(filename.clone());
                }
                hida_files_to_write.push((filename, bytes));
            }
        }
        let mut saved = storage::save_song(
            song,
            audio.as_ref().map(|(b, e)| (b.as_slice(), e.as_str())),
            singer.as_ref().map(|(b, e)| (b.as_slice(), e.as_str())),
        )?;
        for (filename, bytes) in hida_files_to_write {
            storage::save_hida_image(&saved.id, &filename, &bytes)?;
        }
        storage::cleanup_unused_hida_images(&saved.id, &saved.hidot);
        let has_full = match &plan.full {
            FullAudio::Store(kept) => {
                storage::set_full_audio(&saved.id, Some((kept.0.as_slice(), kept.1.as_str())))?;
                true
            }
            FullAudio::Forget => {
                storage::set_full_audio(&saved.id, None)?;
                false
            }
            FullAudio::Keep => plan.had_full,
        };
        saved.has_full_audio = Some(has_full);
        let has_timed_verses = saved.verses.iter().any(|v| v.start_time.is_some());
        let background = match &background_png {
            Some(png) => storage::SidecarUpdate::Save(png.as_slice()),
            None if remove_background => storage::SidecarUpdate::Delete,
            None => storage::SidecarUpdate::Keep,
        };
        let transcript_update = match &transcript {
            Some(t) => storage::SidecarUpdate::Save(t),
            None if singer_replaced || (plan.singer_cut && !has_timed_verses) => {
                storage::SidecarUpdate::Delete
            }
            None => storage::SidecarUpdate::Keep,
        };
        storage::finalize_saved_song(
            &mut saved,
            storage::FinalizeSavedSong {
                old_pitch,
                audio_written,
                background,
                transcript: transcript_update,
                transcript_shift_cut_from: plan.cut_from,
            },
        )?;
        Ok((saved, existed_before))
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r.map_err(|e| e.to_string()));

    let (saved, existed_before) = match res {
        Ok(pair) => pair,
        Err(err) => {
            telemetry::record_song_milestone(&telemetry::SongMilestoneReport {
                action: "song_save_error",
                song_id: req_song_id,
                title: req_title,
                artist: req_artist,
                error_message: Some(err.clone()),
                ..Default::default()
            });
            return Err(internal(err));
        }
    };

    if !existed_before {
        telemetry::record_song_milestone_for("song_created", &saved, None);
    }
    if is_convert {
        telemetry::record_song_milestone_for("song_converted", &saved, None);
    }
    if did_cut {
        telemetry::record_song_milestone_for(
            "audio_cut",
            &saved,
            Some(json!({ "cut_from": cut_from, "cut_to": cut_to })),
        );
    }
    Ok(Json(saved.to_value()))
}

/// A file that came with a request (or was stored): its bytes and extension (with the dot)
type AudioFile = (Vec<u8>, String);

/// The studio's wishes for the karaoke audio of a song being saved
struct AudioRequest {
    /// the singer's recording ended here: cut the song there
    trim_to: Option<f64>,
    /// a recording made on the kept full-length audio: that audio is the song's again
    restore_full: bool,
    /// the user cut off the start up to here and/or the end from `cut_to`, on the audio the studio shows
    cut_from: f64,
    cut_to: Option<f64>,
    /// true when the studio is cutting the singer audio directly (e.g. singer_only before vocal removal)
    cut_target_singer: bool,
}

/// What the save did to the audio, for after the song is stored
struct AudioPlan {
    full: FullAudio,
    /// the song already had a full-length copy
    had_full: bool,
    /// seconds cut off the start of the song audio
    cut_from: f64,
    /// true when the singer file itself was trimmed
    singer_cut: bool,
}

/// What a save does with the full-length copy of the karaoke audio
enum FullAudio {
    /// leave it as it is
    Keep,
    /// keep these bytes (and extension) as the full-length audio
    Store(AudioFile),
    /// delete it
    Forget,
}

/// The song folder's saved file: its bytes and extension (with the dot)
fn read_saved(path: Option<String>) -> Option<AudioFile> {
    let path = PathBuf::from(path.filter(|p| !p.is_empty())?);
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    std::fs::read(&path).ok().map(|bytes| (bytes, ext))
}

fn saved_audio(id: &str) -> Option<AudioFile> {
    read_saved(storage::get_song(id)?.audio_path)
}

fn saved_singer(id: &str) -> Option<AudioFile> {
    read_saved(storage::get_song(id)?.singer_path)
}

/// The audio cut to the part from `from` to `to` seconds as MP3 with its new length; None when there is nothing to cut.
fn trim_song_audio(
    source: &AudioFile,
    from: f64,
    to: Option<f64>,
) -> Result<Option<(Vec<u8>, f64)>, String> {
    let work = tempfile::Builder::new()
        .prefix("singalong-trim-")
        .tempdir()
        .map_err(|e| e.to_string())?;
    let path = work.path().join(format!("audio{}", source.1));
    std::fs::write(&path, &source.0).map_err(|e| e.to_string())?;
    audio::trim_to_mp3(&path, from, to, 192).map_err(|e| format!("חיתוך השיר נכשל: {}", e))
}

/// Applies the cuts the studio asked for to the karaoke audio (and what depends on it: the verse times, a recording of the
/// singer), keeping the full-length audio beside a cut one.
fn plan_audio(
    song: &mut Song,
    audio: &mut Option<AudioFile>,
    singer: &mut Option<AudioFile>,
    request: &AudioRequest,
) -> Result<AudioPlan, String> {
    let id = (!song.id.is_empty()).then(|| song.id.clone());
    let uploaded = audio.as_ref().is_some_and(|(b, _)| !b.is_empty());
    let existing_full = id.as_deref().and_then(storage::full_audio);
    // How much of the full-length audio the saved one lost at its start (a sign the full one is on another timeline)
    let previous_start = id
        .as_deref()
        .and_then(storage::get_song)
        .map(|s| s.audio_trim_start())
        .unwrap_or(0.0);
    let mut full = FullAudio::Keep;
    let mut start = if uploaded { 0.0 } else { previous_start };
    let mut cut_from = 0.0;
    let mut singer_cut = false;

    if request.cut_from > 0.0 || request.cut_to.is_some() {
        let karaoke_source = if uploaded {
            audio.clone()
        } else {
            id.as_deref().and_then(saved_audio)
        };
        if request.cut_target_singer || karaoke_source.is_none() {
            // Cutting the singer audio directly (e.g. singer_only mode before vocal removal, or after replacing singer)
            let own = singer
                .clone()
                .filter(|(b, _)| !b.is_empty())
                .or_else(|| id.as_deref().and_then(saved_singer));
            if let Some(own) = own {
                if let Some((mp3, length)) =
                    trim_song_audio(&own, request.cut_from, request.cut_to)?
                {
                    *singer = Some((mp3, ".mp3".to_string()));
                    song.duration = Some(py::round_to(length, 1));
                    for verse in song.verses.iter_mut() {
                        verse.shift_times(request.cut_from, length);
                    }
                    song.shift_pitch_times(request.cut_from, length);
                    cut_from = request.cut_from;
                    singer_cut = true;
                }
            }
        } else if let Some(source) = karaoke_source {
            match trim_song_audio(&source, request.cut_from, request.cut_to)? {
                Some((mp3, length)) => {
                    *audio = Some((mp3, ".mp3".to_string()));
                    song.duration = Some(py::round_to(length, 1));
                    for verse in song.verses.iter_mut() {
                        verse.shift_times(request.cut_from, length);
                    }
                    song.shift_pitch_times(request.cut_from, length);
                    start += request.cut_from;
                    cut_from = request.cut_from;
                    if uploaded || existing_full.is_none() {
                        full = FullAudio::Store(source);
                    }
                    // When the singer recording shares the karaoke timeline (recorded in the studio, or karaoke was
                    // derived from it in singer-only mode), cut the singer the exact same way so transcription and
                    // forced alignment never run on the cut-off start or end.
                    if song.shares_singer_timeline() {
                        let own = singer
                            .clone()
                            .filter(|(b, _)| !b.is_empty())
                            .or_else(|| id.as_deref().and_then(saved_singer));
                        if let Some(own) = own {
                            if let Some((mp3, _)) =
                                trim_song_audio(&own, request.cut_from, request.cut_to)?
                            {
                                *singer = Some((mp3, ".mp3".to_string()));
                                singer_cut = true;
                            }
                        }
                    }
                }
                None if uploaded => full = FullAudio::Forget,
                None => {}
            }
        }
    } else if let Some(seconds) = request.trim_to {
        // The recording was made on the full-length audio, unless the saved one lost its start
        let source = if uploaded {
            audio.clone()
        } else if previous_start == 0.0 {
            existing_full
                .clone()
                .or_else(|| id.as_deref().and_then(saved_audio))
        } else {
            id.as_deref().and_then(saved_audio)
        };
        if let Some(source) = source {
            match trim_song_audio(&source, 0.0, Some(seconds))? {
                Some((mp3, length)) => {
                    *audio = Some((mp3, ".mp3".to_string()));
                    song.duration = Some(py::round_to(length, 1));
                    song.shift_pitch_times(0.0, length);
                    if uploaded || existing_full.is_none() {
                        full = FullAudio::Store(source);
                    }
                }
                None if uploaded => full = FullAudio::Forget,
                None => {}
            }
        }
    } else if uploaded {
        full = FullAudio::Forget; // new audio: the old full-length one belongs to the old recording
    } else if request.restore_full && previous_start == 0.0 {
        if let Some(kept) = existing_full.clone() {
            if let Some(path) = id
                .as_deref()
                .and_then(storage::get_song)
                .and_then(|s| s.full_audio_path)
            {
                let d = audio::probe_duration(Path::new(&path));
                if d > 0.0 {
                    song.duration = Some(py::round_to(d, 1));
                }
            }
            *audio = Some(kept);
            full = FullAudio::Forget;
        }
    }

    song.audio_trim_start = (start > 0.0).then(|| py::round_to(start, 3));
    Ok(AudioPlan {
        full,
        had_full: existing_full.is_some(),
        cut_from,
        singer_cut,
    })
}

async fn delete_song(UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    if storage::delete_song(&id) {
        agent_sessions::remove(&id);
        Ok(Json(json!({"status": "deleted", "id": id})))
    } else {
        Err(not_found("Song not found"))
    }
}

/// Chunks of a file part, read off the async threads, for a body streamed to the player
fn file_chunks(
    file: std::fs::File,
    length: u64,
) -> impl futures_util::Stream<Item = std::io::Result<Vec<u8>>> {
    use std::io::Read;
    futures_util::stream::unfold(Some((file, length)), |state| async move {
        let (mut file, remaining) = state?;
        if remaining == 0 {
            return None;
        }
        let n = remaining.min(256 << 10) as usize;
        let read = tokio::task::spawn_blocking(move || {
            let mut buf = vec![0u8; n];
            file.read_exact(&mut buf).map(|_| (file, buf))
        })
        .await;
        match read {
            Ok(Ok((file, buf))) => Some((Ok(buf), Some((file, remaining - n as u64)))),
            Ok(Err(e)) => Some((Err(e), None)),
            Err(e) => Some((Err(std::io::Error::other(e.to_string())), None)),
        }
    })
}

/// A file response with Range support (the audio and video players seek), as Starlette's FileResponse. Only the asked
/// part is read from the disk, and anything larger than a single chunk is streamed immediately.
async fn file_response(
    path: &Path,
    media_type: &str,
    filename: Option<&str>,
    request_headers: &HeaderMap,
) -> ApiResult<Response> {
    use std::io::{Seek, SeekFrom};
    let (file, total) = {
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            std::fs::File::open(&path).and_then(|f| f.metadata().map(|m| (f, m.len() as usize)))
        })
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(|_| not_found("File not found"))?
    };
    let mut builder = Response::builder()
        .header(header::CONTENT_TYPE, media_type)
        .header(header::ACCEPT_RANGES, "bytes");
    if let Some(name) = filename {
        let disposition = if name.is_ascii() {
            format!("attachment; filename=\"{}\"", name.replace('"', "\\\""))
        } else {
            format!("attachment; filename*=utf-8''{}", py::quote(name))
        };
        builder = builder.header(header::CONTENT_DISPOSITION, disposition);
    }
    let range = request_headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes="))
        .and_then(|v| {
            let (a, b) = v.split_once('-')?;
            let start: usize = if a.is_empty() {
                total.saturating_sub(b.parse::<usize>().ok()?)
            } else {
                a.parse().ok()?
            };
            let end: usize = if a.is_empty() || b.is_empty() {
                total.saturating_sub(1)
            } else {
                b.parse::<usize>().ok()?.min(total.saturating_sub(1))
            };
            (start <= end && start < total).then_some((start, end))
        });
    let (start, length) = match range {
        Some((start, end)) => (start, end - start + 1),
        None => (0, total),
    };
    let body = if length <= 256 << 10 {
        let bytes = tokio::task::spawn_blocking(move || {
            use std::io::Read;
            let mut file = file;
            if start > 0 {
                file.seek(SeekFrom::Start(start as u64))?;
            }
            let mut buf = vec![0u8; length];
            file.read_exact(&mut buf).map(|_| buf)
        })
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(|e| internal(e.to_string()))?;
        Body::from(bytes)
    } else {
        let file = if start > 0 {
            tokio::task::spawn_blocking(move || {
                let mut file = file;
                file.seek(SeekFrom::Start(start as u64)).map(|_| file)
            })
            .await
            .map_err(|e| internal(e.to_string()))?
            .map_err(|e| internal(e.to_string()))?
        } else {
            file
        };
        Body::from_stream(file_chunks(file, length as u64))
    };
    let response = match range {
        Some((start, end)) => builder
            .status(StatusCode::PARTIAL_CONTENT)
            .header(
                header::CONTENT_RANGE,
                format!("bytes {}-{}/{}", start, end, total),
            )
            .header(header::CONTENT_LENGTH, end - start + 1)
            .body(body),
        None => builder.header(header::CONTENT_LENGTH, total).body(body),
    };
    response.map_err(|e| internal(e.to_string()))
}

fn audio_mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("wav") => "audio/wav",
        Some("m4a" | "mp4") => "audio/mp4",
        Some("ogg" | "oga" | "opus") => "audio/ogg",
        Some("flac") => "audio/flac",
        Some("webm") => "audio/webm",
        Some("aac") => "audio/aac",
        _ => "audio/mpeg",
    }
}

fn video_mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("mkv") => "video/x-matroska",
        _ => "video/mp4",
    }
}

async fn song_audio(UrlPath(id): UrlPath<String>, headers: HeaderMap) -> ApiResult<Response> {
    song_recording_path(
        &id,
        Song::effective_audio_file,
        audio_mime_for,
        false,
        &headers,
    )
    .await
}

/// The karaoke audio before it was cut to the sung part (for recording the singer version again, longer)
async fn song_full_audio(UrlPath(id): UrlPath<String>, headers: HeaderMap) -> ApiResult<Response> {
    song_recording(&id, |s| &s.full_audio_path, audio_mime_for, false, &headers).await
}

/// Validates and normalizes a `pitch_segments` JSON array (`[{start_time, semitones}, ...]`).
fn parse_pitch_segments_value(value: &Value) -> ApiResult<Vec<pitch::PitchPoint>> {
    let Some(items) = value.as_array() else {
        return Err(bad_request("רשימת מקטעי הטון אינה תקינה"));
    };
    if items.is_empty() {
        return Ok(pitch::uniform_profile(0));
    }
    if items.len() > pitch::MAX_SEGMENTS {
        return Err(bad_request(format!(
            "ניתן להגדיר עד {} מקטעי טון בשיר",
            pitch::MAX_SEGMENTS
        )));
    }
    let mut points = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            return Err(bad_request("מקטע טון חייב להיות אובייקט"));
        };
        let Some(start_time) = obj
            .get("start_time")
            .and_then(Value::as_f64)
            .filter(|t| t.is_finite() && *t >= 0.0)
        else {
            return Err(bad_request(
                "זמן התחלה של מקטע טון חייב להיות מספר לא שלילי",
            ));
        };
        let Some(semitones) = obj
            .get("semitones")
            .and_then(Value::as_i64)
            .filter(|n| *n >= pitch::MIN_SEMITONES as i64 && *n <= pitch::MAX_SEMITONES as i64)
            .map(|n| n as i32)
        else {
            return Err(bad_request(format!(
                "שינוי הטון צריך להיות מספר שלם בין {} ל-{}",
                pitch::MIN_SEMITONES,
                pitch::MAX_SEMITONES
            )));
        };
        points.push(pitch::PitchPoint {
            start_time,
            semitones,
        });
    }
    Ok(pitch::normalize_profile(&points, 0))
}

/// Sets the karaoke key shift (`pitch_segments` list or uniform `pitch_semitones` in -6..=6) for a saved song (works
/// for two-versions karaoke, vocal-removed singer-only karaoke, and imported karaoke videos).
async fn set_song_pitch(
    UrlPath(id): UrlPath<String>,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    let body = parse_body(&body)?;
    let profile = match body.get("pitch_segments") {
        Some(v) if !v.is_null() => parse_pitch_segments_value(v)?,
        _ => match body.get("pitch_semitones") {
            Some(Value::Null) => pitch::uniform_profile(0),
            Some(v) => match v
                .as_i64()
                .filter(|n| *n >= pitch::MIN_SEMITONES as i64 && *n <= pitch::MAX_SEMITONES as i64)
            {
                Some(n) => pitch::uniform_profile(n as i32),
                None => {
                    return Err(bad_request(format!(
                        "שינוי הטון צריך להיות מספר שלם בין {} ל-{}",
                        pitch::MIN_SEMITONES,
                        pitch::MAX_SEMITONES
                    )))
                }
            },
            None => {
                return Err(unprocessable(
                    "Field required: pitch_semitones or pitch_segments",
                ))
            }
        },
    };
    let updated = tokio::task::spawn_blocking(move || -> ApiResult<Song> {
        let song = storage::get_song(&id).ok_or_else(|| not_found("Song not found"))?;
        if !song.has_audio() && !song.is_video() {
            return Err(bad_request("לשיר אין גרסת קריוקי שניתן לשנות לה טון"));
        }
        pitch::sync_song_media_profile(&id, &profile).map_err(internal)?;
        storage::set_pitch_profile(&id, &profile)
            .map_err(|e| internal(e.to_string()))?
            .ok_or_else(|| not_found("Song not found"))
    })
    .await
    .map_err(|e| internal(e.to_string()))??;
    Ok(Json(updated.to_value()))
}

/// Pitch-shifts an uploaded audio file in memory and returns MP3 bytes (used for studio preview before an unsaved
/// song — e.g. a karaoke video being converted — is persisted to disk).
async fn audio_pitch_shift(multipart: Multipart) -> ApiResult<Response> {
    let mut form = read_form(multipart, &["audio"]).await?;
    let Some((bytes, ext)) = form.audio("audio") else {
        return Err(bad_request("לא נשלח קובץ שמע"));
    };
    let segs_text = form.text("pitch_segments").trim().to_string();
    let profile = if !segs_text.is_empty() {
        let parsed: Value = serde_json::from_str(&segs_text)
            .map_err(|_| bad_request("רשימת מקטעי הטון אינה תקינה"))?;
        parse_pitch_segments_value(&parsed)?
    } else {
        let semitones = form
            .text("semitones")
            .trim()
            .parse::<i32>()
            .ok()
            .filter(|n| (pitch::MIN_SEMITONES..=pitch::MAX_SEMITONES).contains(n))
            .ok_or_else(|| {
                bad_request(format!(
                    "שינוי הטון צריך להיות מספר שלם בין {} ל-{}",
                    pitch::MIN_SEMITONES,
                    pitch::MAX_SEMITONES
                ))
            })?;
        pitch::uniform_profile(semitones)
    };
    let mp3 = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let work = tempfile::Builder::new()
            .prefix("singalong-pitch-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        let path = work.path().join(format!("audio{}", ext));
        std::fs::write(&path, &bytes).map_err(|e| e.to_string())?;
        pitch::shift_audio_profile_to_mp3(&path, &profile, 192)
    })
    .await
    .map_err(|e| internal(e.to_string()))?
    .map_err(|e| bad_request(format!("שינוי הטון נכשל: {}", e)))?;
    Response::builder()
        .header(header::CONTENT_TYPE, "audio/mpeg")
        .body(Body::from(mp3))
        .map_err(|e| internal(e.to_string()))
}

/// The user's correction of a song's tempo: body `{"bpm": 120.5}`, or `{"bpm": null}` for no tempo. (The tempo itself is
/// detected in the background and kept in the song, see `bpm`; the song list carries it.)
async fn set_song_bpm(
    UrlPath(id): UrlPath<String>,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    let body = parse_body(&body)?;
    let bpm = match body.get("bpm") {
        Some(Value::Null) => None,
        Some(v) => match v.as_f64().filter(|b| (MIN_BPM..=MAX_BPM).contains(b)) {
            Some(b) => Some(b),
            None => {
                return Err(bad_request(format!(
                    "הקצב צריך להיות מספר בין {} ל-{}",
                    MIN_BPM, MAX_BPM
                )))
            }
        },
        None => return Err(unprocessable("Field required: bpm")),
    };
    let id_for_tel = id.clone();
    let found = tokio::task::spawn_blocking(move || {
        let prev_bpm = storage::get_song(&id).and_then(|s| s.bpm.value());
        storage::set_bpm(&id, bpm)
            .map(|found| (found, prev_bpm, bpm.map(|b| (b * 10.0).round() / 10.0)))
    })
    .await
    .map_err(|e| internal(e.to_string()))?
    .map_err(|e| internal(e.to_string()))?;
    match found {
        (true, prev_bpm, bpm) => {
            telemetry::record_bpm_override(&id_for_tel, prev_bpm, bpm);
            Ok(Json(json!({ "bpm": bpm })))
        }
        (false, _, _) => Err(not_found("Song not found")),
    }
}

/// The tempos the page accepts for a correction
const MIN_BPM: f64 = 30.0;
const MAX_BPM: f64 = 300.0;

/// The saved recording with the singer's voice
async fn song_singer(UrlPath(id): UrlPath<String>, headers: HeaderMap) -> ApiResult<Response> {
    song_recording(&id, |s| &s.singer_path, audio_mime_for, false, &headers).await
}

/// The imported karaoke video of a song (played in the page, so not offered as a download)
async fn song_video(UrlPath(id): UrlPath<String>, headers: HeaderMap) -> ApiResult<Response> {
    song_recording_path(
        &id,
        Song::effective_video_file,
        video_mime_for,
        false,
        &headers,
    )
    .await
}

/// The sound of an imported video as an MP3: the karaoke version when the song is turned into a regular one
async fn song_video_audio(UrlPath(id): UrlPath<String>) -> ApiResult<Response> {
    let mp3 = tokio::task::spawn_blocking(move || -> ApiResult<Vec<u8>> {
        let path = storage::get_song(&id)
            .and_then(|s| s.video_path.map(PathBuf::from))
            .filter(|p| p.exists())
            .ok_or_else(|| not_found("Video not found"))?;
        audio::convert_to_mp3(&path, 192)
            .map_err(|e| bad_request(format!("לא ניתן לקרוא את השמע של הסרטון: {}", e)))
    })
    .await
    .map_err(|e| internal(e.to_string()))??;
    Response::builder()
        .header(header::CONTENT_TYPE, "audio/mpeg")
        .body(Body::from(mp3))
        .map_err(|e| internal(e.to_string()))
}

async fn song_recording_path(
    id: &str,
    path_of: fn(&Song) -> Option<PathBuf>,
    mime_of: fn(&Path) -> &'static str,
    as_download: bool,
    headers: &HeaderMap,
) -> ApiResult<Response> {
    let song_id = id.to_string();
    let path = tokio::task::spawn_blocking(move || -> ApiResult<PathBuf> {
        let song = storage::get_song(&song_id);
        let Some(path) = song.as_ref().and_then(path_of) else {
            return Err(not_found("Audio file not found"));
        };
        if !path.exists() {
            return Err(not_found("Audio file missing on disk"));
        }
        Ok(path)
    })
    .await
    .map_err(|e| internal(e.to_string()))??;
    let media_type = mime_of(&path);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|_| as_download);
    file_response(&path, media_type, name.as_deref(), headers).await
}

async fn song_recording(
    id: &str,
    path_of: fn(&Song) -> &Option<String>,
    mime_of: fn(&Path) -> &'static str,
    as_download: bool,
    headers: &HeaderMap,
) -> ApiResult<Response> {
    let song_id = id.to_string();
    let path = tokio::task::spawn_blocking(move || -> ApiResult<PathBuf> {
        let song = storage::get_song(&song_id);
        let Some(audio_path) = song
            .as_ref()
            .and_then(|s| path_of(s).as_deref())
            .filter(|p| !p.is_empty())
        else {
            return Err(not_found("Audio file not found"));
        };
        let path = PathBuf::from(audio_path);
        if !path.exists() {
            return Err(not_found("Audio file missing on disk"));
        }
        Ok(path)
    })
    .await
    .map_err(|e| internal(e.to_string()))??;
    let media_type = mime_of(&path);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|_| as_download);
    file_response(&path, media_type, name.as_deref(), headers).await
}

async fn song_background(UrlPath(id): UrlPath<String>, headers: HeaderMap) -> ApiResult<Response> {
    let path = tokio::task::spawn_blocking(move || {
        let path = storage::background_path(&id);
        path.exists().then_some(path)
    })
    .await
    .map_err(|e| internal(e.to_string()))?
    .ok_or_else(|| not_found("Background not found"))?;
    let media_type = match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        _ => "image/png",
    };
    let mut response = file_response(&path, media_type, None, &headers).await?;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Ok(response)
}

async fn song_hida_image(
    UrlPath((id, filename)): UrlPath<(String, String)>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let filename_for_check = filename.clone();
    let path = tokio::task::spawn_blocking(move || {
        storage::hida_image_path(&id, &filename_for_check).filter(|p| p.exists())
    })
    .await
    .map_err(|e| internal(e.to_string()))?
    .ok_or_else(|| not_found("Hida image not found"))?;
    let mime = mime_for(&filename);
    file_response(&path, mime, None, &headers).await
}

// ---------------------------------------------------------------- custom slides

async fn list_slides() -> Json<Value> {
    let list = tokio::task::spawn_blocking(slides::list_slides)
        .await
        .unwrap_or_default();
    Json(Value::Array(
        list.iter().map(slides::CustomSlide::to_value).collect(),
    ))
}

async fn get_slide(UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    tokio::task::spawn_blocking(move || slides::get_slide(&id))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map(|s| Json(s.to_value()))
        .ok_or_else(|| not_found("Slide not found"))
}

async fn save_slide(multipart: Multipart) -> ApiResult<Json<Value>> {
    let mut form = read_form(multipart, &["image_file", "audio_file", "video_file"]).await?;
    let Some(Value::String(slide_json)) = form.fields.get("slide_json") else {
        return Err(unprocessable("Field required: slide_json"));
    };
    let slide: slides::CustomSlide = serde_json::from_str(slide_json)
        .map_err(|e| bad_request(format!("Invalid slide JSON: {}", e)))?;
    let take_file = |files: &mut std::collections::HashMap<String, (String, Vec<u8>)>,
                     key: &str| {
        files
            .remove(key)
            .and_then(|(name, bytes)| (!bytes.is_empty()).then(|| (bytes, suffix(&name))))
    };
    let upload = slides::SlideMediaUpload {
        image: take_file(&mut form.files, "image_file"),
        audio: take_file(&mut form.files, "audio_file"),
        video: take_file(&mut form.files, "video_file"),
        remove_image: form.text("remove_image") == "1",
        remove_audio: form.text("remove_audio") == "1",
        remove_video: form.text("remove_video") == "1",
    };
    let saved = tokio::task::spawn_blocking(move || slides::save_slide(slide, upload))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(bad_request)?;
    Ok(Json(saved.to_value()))
}

async fn delete_slide(UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    let id_for_delete = id.clone();
    let deleted = tokio::task::spawn_blocking(move || slides::delete_slide(&id_for_delete))
        .await
        .map_err(|e| internal(e.to_string()))?;
    if deleted {
        Ok(Json(json!({"status": "deleted", "id": id})))
    } else {
        Err(not_found("Slide not found"))
    }
}

#[derive(serde::Deserialize)]
struct SlideAutoOrderRequest {
    #[serde(default)]
    unpinned_ids: Vec<String>,
    #[serde(default)]
    pinned_ids: Vec<String>,
}

async fn update_slide_auto_order(Json(req): Json<SlideAutoOrderRequest>) -> ApiResult<Json<Value>> {
    let list = tokio::task::spawn_blocking(move || {
        slides::update_auto_order(&req.unpinned_ids, &req.pinned_ids)
    })
    .await
    .map_err(|e| internal(e.to_string()))?
    .map_err(internal)?;
    Ok(Json(Value::Array(
        list.iter().map(slides::CustomSlide::to_value).collect(),
    )))
}

async fn slide_image(UrlPath(id): UrlPath<String>, headers: HeaderMap) -> ApiResult<Response> {
    let path =
        tokio::task::spawn_blocking(move || slides::get_slide(&id).and_then(|s| s.image_file()))
            .await
            .map_err(|e| internal(e.to_string()))?
            .ok_or_else(|| not_found("Slide image not found"))?;
    let mime = mime_for(&file_name_of(&path));
    file_response(&path, mime, None, &headers).await
}

async fn slide_audio(UrlPath(id): UrlPath<String>, headers: HeaderMap) -> ApiResult<Response> {
    let path =
        tokio::task::spawn_blocking(move || slides::get_slide(&id).and_then(|s| s.audio_file()))
            .await
            .map_err(|e| internal(e.to_string()))?
            .ok_or_else(|| not_found("Slide audio not found"))?;
    let mime = audio_mime_for(&path);
    file_response(&path, mime, None, &headers).await
}

async fn slide_video(UrlPath(id): UrlPath<String>, headers: HeaderMap) -> ApiResult<Response> {
    let path =
        tokio::task::spawn_blocking(move || slides::get_slide(&id).and_then(|s| s.video_file()))
            .await
            .map_err(|e| internal(e.to_string()))?
            .ok_or_else(|| not_found("Slide video not found"))?;
    file_response(&path, video_mime_for(&path), None, &headers).await
}

async fn slide_thumbnail(UrlPath(id): UrlPath<String>, headers: HeaderMap) -> ApiResult<Response> {
    let path = tokio::task::spawn_blocking(move || {
        let slide = slides::get_slide(&id).ok_or_else(|| not_found("Slide not found"))?;
        slides::ensure_video_thumbnail(&slide).map_err(|_| not_found("Slide thumbnail not found"))
    })
    .await
    .map_err(|e| internal(e.to_string()))??;
    file_response(&path, "image/png", None, &headers).await
}

async fn song_transcript(UrlPath(id): UrlPath<String>, headers: HeaderMap) -> ApiResult<Response> {
    let path = tokio::task::spawn_blocking(move || {
        let path = storage::transcript_path(&id);
        path.exists().then_some(path)
    })
    .await
    .map_err(|e| internal(e.to_string()))?
    .ok_or_else(|| not_found("Transcript not found"))?;
    file_response(&path, "application/json", None, &headers).await
}

async fn song_forced_alignment_review(UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    let review = tokio::task::spawn_blocking(move || -> ApiResult<Value> {
        let song = storage::get_song(&id).ok_or_else(|| not_found("Song not found"))?;
        let transcript =
            storage::read_transcript(&id).ok_or_else(|| not_found("Transcript not found"))?;
        let verses: Vec<String> = song
            .verses
            .iter()
            .map(|v| v.text.clone().unwrap_or_default())
            .collect();
        auto_timing::review_from_transcript(&verses, &transcript)
            .ok_or_else(|| not_found("Forced alignment not available"))
    })
    .await
    .map_err(|e| internal(e.to_string()))??;
    Ok(Json(review))
}

async fn song_lrc(UrlPath(id): UrlPath<String>, headers: HeaderMap) -> ApiResult<Response> {
    let id_for_check = id.clone();
    let path = tokio::task::spawn_blocking(move || {
        let path = storage::lrc_path(&id_for_check);
        path.exists().then_some(path)
    })
    .await
    .map_err(|e| internal(e.to_string()))?
    .ok_or_else(|| not_found("LRC file not found"))?;
    file_response(
        &path,
        "text/plain; charset=utf-8",
        Some(&format!("{}.lrc", id)),
        &headers,
    )
    .await
}

// ---------------------------------------------------------------- audio from a link, and AI

async fn audio_from_url(body: axum::body::Bytes) -> ApiResult<Response> {
    let body = parse_body(&body)?;
    let url = required_str(&body, "url")?;
    let (mp3, info) = youtube::download_audio_mp3(&url)
        .await
        .map_err(|e| bad_request(e.0))?;
    // Titles may be Hebrew, so send metadata percent-encoded in headers
    Response::builder()
        .header(header::CONTENT_TYPE, "audio/mpeg")
        .header("X-Audio-Title", py::quote(&info.title))
        .header("X-Audio-Artist", py::quote(&info.artist))
        .body(Body::from(mp3))
        .map_err(|e| internal(e.to_string()))
}

fn string_list(v: Option<&Value>) -> Option<Vec<String>> {
    match v {
        Some(Value::Array(items)) => items.iter().map(|i| i.as_str().map(String::from)).collect(),
        _ => None,
    }
}

#[derive(Deserialize)]
struct ArtistLookupQuery {
    title: Option<String>,
}

async fn find_artists(Query(q): Query<ArtistLookupQuery>) -> Json<Value> {
    let title = q.title.unwrap_or_default();
    let trimmed = py::strip(&title);
    let artists = artist_search::find_artists(trimmed).await;
    Json(json!({
        "title": trimmed,
        "artists": artists,
    }))
}
async fn ai_find_lyrics(body: axum::body::Bytes) -> ApiResult<Json<Value>> {
    let body = parse_body(&body)?;
    let (title, artist) = (
        required_str(&body, "title")?,
        required_str(&body, "artist")?,
    );
    gemini_lyrics::find_lyrics(&title, &artist)
        .await
        .map(dict_response)
        .map_err(|e| bad_request(e.0))
}

async fn ai_generate_background(body: axum::body::Bytes) -> ApiResult<Json<Value>> {
    let body = parse_body(&body)?;
    let title = required_str(&body, "title")?;
    let artist = optional_str(&body, "artist");
    let lyrics = optional_str(&body, "lyrics");
    let prompt = optional_str(&body, "prompt");
    // The text's color on the slide: the show's default unless the page says otherwise
    let text_color = Some(optional_str(&body, "text_color"))
        .filter(|c| crate::theme::is_hex_color(c))
        .unwrap_or_else(|| crate::theme::Theme::default().text_color);
    gemini_background::generate_background(&title, &artist, &lyrics, &prompt, &text_color)
        .await
        .map(dict_response)
        .map_err(|e| bad_request(e.0))
}

async fn ai_find_singer(body: axum::body::Bytes) -> ApiResult<Json<Value>> {
    let body = parse_body(&body)?;
    let (title, artist) = (
        required_str(&body, "title")?,
        required_str(&body, "artist")?,
    );
    karaoke_search::find_singer(&title, &artist, &optional_str(&body, "request"))
        .await
        .map(dict_response)
        .map_err(|e| bad_request(e.0))
}

async fn ai_find_karaoke(body: axum::body::Bytes) -> ApiResult<Json<Value>> {
    let body = parse_body(&body)?;
    let (title, artist) = (
        required_str(&body, "title")?,
        required_str(&body, "artist")?,
    );
    karaoke_search::find_karaoke(&title, &artist, &optional_str(&body, "request"))
        .await
        .map(dict_response)
        .map_err(|e| bad_request(e.0))
}

/// Import a karaoke video as a song of its own, as it is: a background job (the page polls `job_status`, and the finished
/// song is the job's JSON result). Form fields: `title`, `artist`, and the video as the file `video_file` or the link `url`
/// (a YouTube link). A blank title is taken from the link or the file name.
async fn import_video_start(multipart: Multipart) -> ApiResult<Json<Value>> {
    let mut form = read_form(multipart, &["video_file"]).await?;
    let (title, artist, url) = (
        form.text("title").trim().to_string(),
        form.text("artist").trim().to_string(),
        form.text("url").trim().to_string(),
    );
    let upload = form.files.remove("video_file");
    if upload.is_none() && url.is_empty() {
        return Err(bad_request("בחר קובץ וידאו או הדבק קישור"));
    }
    if !title.is_empty() && storage::has_song_by(&title, &artist) {
        return Err(bad_request(storage::duplicate_song_message(&title)));
    }
    let work = tempfile::Builder::new()
        .prefix("singalong-import-")
        .tempdir()
        .map_err(|e| internal(e.to_string()))?;
    let mut file_stem = String::new();
    let input = match upload {
        Some((name, bytes)) => {
            file_stem = Path::new(&name)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let path = work.path().join("input.mp4");
            std::fs::write(&path, bytes).map_err(|e| internal(e.to_string()))?;
            Some(path)
        }
        None => None,
    };

    let id = jobs::create("מתחיל");
    let job = id.clone();
    let mode = if input.is_some() { "file" } else { "url" };
    let req_title = (!title.is_empty()).then(|| title.clone());
    let req_artist = (!artist.is_empty()).then(|| artist.clone());
    let started = Instant::now();
    tokio::spawn(async move {
        let report = |text: &str| jobs::update(&job, text, None);
        match import_video_job(&report, work.path(), title, artist, url, input, file_stem).await {
            Ok(song) => {
                telemetry::record_media_import(&telemetry::MediaImportReport {
                    action: "video_import",
                    mode,
                    song_id: song.get("id").and_then(Value::as_str).map(String::from),
                    title: song
                        .get("title")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .or(req_title),
                    artist: song
                        .get("artist")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .or(req_artist),
                    song_count: 1,
                    imported_count: 1,
                    duration_sec: song.get("duration").and_then(Value::as_f64),
                    latency_ms: started.elapsed().as_millis() as u64,
                    ..Default::default()
                });
                jobs::finish_with_type(
                    &job,
                    serde_json::to_vec(&song).unwrap_or_default(),
                    "application/json",
                )
            }
            Err(e) => {
                log::warn(&format!("importing a video failed: {}", e));
                telemetry::record_media_import(&telemetry::MediaImportReport {
                    action: "video_import",
                    mode,
                    title: req_title,
                    artist: req_artist,
                    song_count: 1,
                    failed_count: 1,
                    latency_ms: started.elapsed().as_millis() as u64,
                    error_stage: Some("video_import".into()),
                    error_message: Some(e.clone()),
                    ..Default::default()
                });
                jobs::fail(&job, &e)
            }
        }
    });
    Ok(Json(json!({"job_id": id})))
}

async fn import_video_job(
    report: &(dyn Fn(&str) + Sync),
    work: &Path,
    mut title: String,
    mut artist: String,
    url: String,
    input: Option<PathBuf>,
    file_stem: String,
) -> Result<Value, String> {
    let video = match input {
        Some(path) => path,
        None => {
            report("מוריד את הסרטון מיוטיוב (זה יכול לקחת כמה דקות)");
            let (path, info) = youtube::download_video(&url, work).await.map_err(|e| e.0)?;
            if title.is_empty() {
                title = info.title;
            }
            if artist.is_empty() {
                artist = info.artist;
            }
            path
        }
    };
    if title.is_empty() {
        title = file_stem.replace(['_', '.'], " ").trim().to_string();
    }
    if title.is_empty() {
        return Err("חסר שם לשיר".into());
    }
    report("בודק את הסרטון");
    let probe_path = video.clone();
    let info = tokio::task::spawn_blocking(move || crate::h264::probe(&probe_path))
        .await
        .map_err(|e| e.to_string())??;
    report("מחשב את הקצב (BPM)");
    let bpm_path = video.clone();
    let bpm = tokio::task::spawn_blocking(move || crate::bpm::detect(&bpm_path))
        .await
        .map_err(|e| e.to_string())?;
    report("שומר בספרייה");
    let (link, duration) = (url.clone(), info.duration);
    let song = tokio::task::spawn_blocking(move || {
        storage::import_video_song(&title, &artist, &link, duration, bpm, &video)
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(song.to_value())
}

// ---------------------------------------------------------------- importing a list of songs from a CSV file

/// The running CSV import's job id and number of songs (one at a time: they would compete for the same list)
static CSV_IMPORT: std::sync::Mutex<Option<(String, usize)>> = std::sync::Mutex::new(None);

/// Stop the batch after this many songs in a row that were found but could not be downloaded or saved (YouTube
/// refusing downloads, say): going on would only use up the day's search quota.
const MAX_FAILED_IN_A_ROW: usize = 5;

/// Import every song of a CSV file (form file `csv_file`; columns for the song's name and the artist, optionally a YouTube
/// link, see `csv_import`) as a karaoke video, a song after the other, with no questions: a song without a link is
/// searched on YouTube and the best result is taken. A background job: `job_status` shows how far it is (its `detail` has
/// the counts), the result is the summary, and `POST /api/jobs/{id}/cancel` stops it after the current song.
async fn import_csv_start(multipart: Multipart) -> ApiResult<Json<Value>> {
    let mut form = read_form(multipart, &["csv_file"]).await?;
    let (_, bytes) = form
        .files
        .remove("csv_file")
        .ok_or_else(|| bad_request("בחר קובץ CSV"))?;
    let rows = csv_import::parse(&bytes).map_err(bad_request)?;
    if rows.is_empty() {
        return Err(bad_request("בקובץ אין שירים (יש רק שורת כותרת)"));
    }
    if rows.iter().any(|r| r.url.is_empty()) {
        karaoke_search::api_key().map_err(|e| bad_request(e.0))?;
    }
    let mut running = CSV_IMPORT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((id, _)) = running.as_ref() {
        if jobs::status(id).is_some_and(|s| s["state"] == "running") {
            return Err(bad_request(
                "ייבוא מקובץ כבר רץ. אפשר לחכות לו או לעצור אותו.",
            ));
        }
    }
    let count = rows.len();
    let id = jobs::create("מתחיל");
    *running = Some((id.clone(), count));
    let job = id.clone();
    let started = Instant::now();
    tokio::spawn(async move {
        let summary = import_csv_job(&job, rows).await;
        let arr_len = |k: &str| summary.get(k).and_then(Value::as_array).map_or(0, Vec::len);
        let stopped = summary
            .get("stopped")
            .and_then(Value::as_str)
            .map(String::from);
        let canceled = summary
            .get("cancelled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        telemetry::record_media_import(&telemetry::MediaImportReport {
            action: "csv_import",
            mode: "csv",
            song_count: count,
            imported_count: arr_len("imported"),
            skipped_count: arr_len("skipped"),
            failed_count: arr_len("failed"),
            canceled,
            latency_ms: started.elapsed().as_millis() as u64,
            error_stage: stopped.as_ref().map(|_| "csv_stopped".into()),
            error_message: stopped,
            ..Default::default()
        });
        jobs::finish_with_type(
            &job,
            serde_json::to_vec(&summary).unwrap_or_default(),
            "application/json",
        );
    });
    Ok(Json(json!({"job_id": id, "count": count})))
}

/// The CSV import that is running, if any, so a page that was reloaded can follow it again: {job_id, count} or {job_id: null}
async fn import_csv_active() -> Json<Value> {
    let running = CSV_IMPORT.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match running {
        Some((id, count)) if jobs::status(&id).is_some_and(|s| s["state"] == "running") => {
            Json(json!({"job_id": id, "count": count}))
        }
        _ => Json(json!({"job_id": null})),
    }
}

async fn job_cancel(UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    if jobs::request_cancel(&id) {
        Ok(Json(json!({"ok": true})))
    } else {
        Err(not_found("No running job"))
    }
}

/// What happened to one song of the list
enum RowOutcome {
    Imported {
        title: String,
        url: String,
    },
    /// Nothing to do: the song is in the library already
    Skipped(String),
    /// This song could not be imported (the second is whether it was found: the video itself is what failed)
    Failed(String, bool),
    /// Nothing else can be imported now (no search quota left, a bad key)
    Stop(String),
}

fn row_json(row: &csv_import::Row, reason: &str) -> Value {
    // yt-dlp's complaints can run to several lines
    let reason: String = reason
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(200)
        .collect();
    json!({"line": row.line, "title": row.title, "artist": row.artist, "reason": reason})
}

/// What the page shows while the import runs: where it is, the counts so far and the latest failures
fn batch_detail(
    index: usize,
    total: usize,
    current: &str,
    imported: &[Value],
    skipped: &[Value],
    failed: &[Value],
) -> Value {
    json!({
        "index": index + 1, "total": total, "current": current,
        "imported": imported.len(), "skipped": skipped.len(), "failed": failed.len(),
        "recent_failures": failed.iter().rev().take(5).rev().collect::<Vec<_>>(),
    })
}

async fn import_csv_job(job: &str, rows: Vec<csv_import::Row>) -> Value {
    let total = rows.len();
    let (mut imported, mut skipped, mut failed): (Vec<Value>, Vec<Value>, Vec<Value>) =
        (Vec::new(), Vec::new(), Vec::new());
    let (mut in_a_row, mut stopped, mut cancelled, mut processed) = (0, None::<String>, false, 0);
    for (index, row) in rows.iter().enumerate() {
        if jobs::cancel_requested(job) {
            cancelled = true;
            break;
        }
        let name = if row.artist.is_empty() {
            row.title.clone()
        } else {
            format!("{} – {}", row.title, row.artist)
        };
        let progress = index as f64 / total as f64;
        let step = |text: &str| {
            jobs::update(
                job,
                &format!("{} מתוך {}: {} · {}", index + 1, total, name, text),
                Some(progress),
            );
        };
        jobs::set_detail(
            job,
            batch_detail(index, total, &name, &imported, &skipped, &failed),
        );
        let outcome = import_csv_row(&step, row).await;
        processed = index + 1;
        match outcome {
            RowOutcome::Imported { title, url } => {
                in_a_row = 0;
                imported.push(
                    json!({"line": row.line, "title": title, "artist": row.artist, "url": url}),
                );
            }
            RowOutcome::Skipped(reason) => skipped.push(row_json(row, &reason)),
            RowOutcome::Failed(reason, found) => {
                log::warn(&format!(
                    "csv import: row {} ({}) failed: {}",
                    row.line, name, reason
                ));
                in_a_row = if found { in_a_row + 1 } else { 0 };
                failed.push(row_json(row, &reason));
                if in_a_row >= MAX_FAILED_IN_A_ROW {
                    stopped = Some(format!("{} שירים ברצף נמצאו אבל לא ירדו. הייבוא נעצר כדי לא לבזבז את מכסת החיפוש. אפשר לנסות שוב מאוחר יותר: שירים שכבר יובאו ידולגו.", MAX_FAILED_IN_A_ROW));
                }
            }
            RowOutcome::Stop(reason) => {
                failed.push(row_json(row, &reason));
                stopped = Some(format!("{} שאר השירים לא נבדקו. אפשר להעלות את אותו הקובץ שוב: שירים שכבר יובאו ידולגו.", reason));
            }
        }
        jobs::set_detail(
            job,
            batch_detail(index, total, &name, &imported, &skipped, &failed),
        );
        if stopped.is_some() {
            break;
        }
    }
    json!({
        "total": total,
        "imported": imported,
        "skipped": skipped,
        "failed": failed,
        "not_processed": total - processed,
        "cancelled": cancelled,
        "stopped": stopped,
    })
}

async fn import_csv_row(step: &(dyn Fn(&str) + Sync), row: &csv_import::Row) -> RowOutcome {
    if row.title.is_empty() {
        return RowOutcome::Failed("חסר שם שיר".into(), false);
    }
    let library = tokio::task::spawn_blocking(|| storage::list_songs(None))
        .await
        .unwrap_or_default();
    if library
        .iter()
        .any(|s| csv_import::is_same_song(&row.title, &row.artist, s.title(), s.artist()))
    {
        return RowOutcome::Skipped("כבר בספרייה".into());
    }
    let mut url = row.url.clone();
    if url.is_empty() {
        if row.artist.is_empty() {
            return RowOutcome::Failed("חסר שם אמן, ואין קישור: אי אפשר לחפש".into(), false);
        }
        step("מחפש ביוטיוב");
        match karaoke_search::find_karaoke(&row.title, &row.artist, "").await {
            Ok(found) => {
                url = found
                    .get("video")
                    .and_then(|v| v.get("url"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            }
            Err(e) if karaoke_search::is_fatal(&e) => return RowOutcome::Stop(e.0),
            Err(e) => return RowOutcome::Failed(e.0, false),
        }
    }
    if library
        .iter()
        .any(|s| !url.is_empty() && s.youtube_url.as_deref().unwrap_or("") == url)
    {
        return RowOutcome::Skipped("הסרטון כבר בספרייה".into());
    }
    let title = row.title.clone();
    let work = match tempfile::Builder::new()
        .prefix("singalong-import-")
        .tempdir()
    {
        Ok(work) => work,
        Err(e) => return RowOutcome::Failed(e.to_string(), true),
    };
    match import_video_job(
        step,
        work.path(),
        title,
        row.artist.clone(),
        url.clone(),
        None,
        String::new(),
    )
    .await
    {
        Ok(song) => RowOutcome::Imported {
            title: song
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            url,
        },
        Err(e) => RowOutcome::Failed(e, true),
    }
}

/// Start removing the voice from a recording (form file `audio`): a background job, see `job_status` / `job_result`.
async fn remove_vocals_start(multipart: Multipart) -> ApiResult<Json<Value>> {
    let mut form = read_form(multipart, &["audio"]).await?;
    let (bytes, ext) = form
        .audio("audio")
        .ok_or_else(|| unprocessable("Field required: audio"))?;
    let work = tempfile::Builder::new()
        .prefix("singalong-vocals-")
        .tempdir()
        .map_err(|e| internal(e.to_string()))?;
    let input = work.path().join(format!("input{}", ext));
    std::fs::write(&input, bytes).map_err(|e| internal(e.to_string()))?;

    let id = jobs::create("מתחיל");
    let job = id.clone();
    tokio::spawn(async move {
        let _work = work; // the recording is deleted when the job ends
        match vocal_queue::run_vocal_removal_job(input, &job).await {
            Ok(outcome) => jobs::finish(&job, outcome.mp3),
            Err(e) => jobs::fail(&job, &e),
        }
    });
    Ok(Json(json!({"job_id": id})))
}

// ---------------------------------------------------------------- AI song preparation agent

async fn ai_prepare_song(multipart: Multipart) -> ApiResult<Json<Value>> {
    let mut form = read_form(multipart, &["karaoke_file", "singer_file"]).await?;
    let opt = |key: &str| {
        let s = form.text(key);
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_string())
    };
    let title = opt("title").ok_or_else(|| unprocessable("נדרש שם שיר."))?;
    let artist = opt("artist").ok_or_else(|| unprocessable("נדרש שם אמן."))?;
    let audio_mode = opt("audio_mode")
        .filter(|s| matches!(s.as_str(), "singer_only" | "two_versions"))
        .unwrap_or_else(|| "singer_only".into());
    let karaoke_url = opt("karaoke_url");
    let singer_url = opt("singer_url");
    let lyrics = opt("lyrics");
    let guidance = opt("guidance");
    let karaoke_file = form.audio("karaoke_file");
    let singer_file = form.audio("singer_file");

    let job_id = song_agent::start_prepare_song(song_agent::PrepareSongRequest {
        title,
        artist,
        audio_mode,
        karaoke_file,
        karaoke_url,
        singer_file,
        singer_url,
        lyrics,
        guidance,
        batch_id: None,
        pin_karaoke: None,
    });
    Ok(Json(json!({"job_id": job_id})))
}

async fn ai_retry_song(
    UrlPath(id): UrlPath<String>,
    multipart: Multipart,
) -> ApiResult<Json<Value>> {
    let mut form = read_form(multipart, &["karaoke_file", "singer_file"]).await?;
    let opt = |key: &str| {
        let s = form.text(key);
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_string())
    };
    let guidance = opt("guidance");
    let karaoke_url = opt("karaoke_url");
    let singer_url = opt("singer_url");
    let karaoke_file = form.audio("karaoke_file");
    let singer_file = form.audio("singer_file");

    let id_for_check = id.clone();
    let exists = tokio::task::spawn_blocking(move || storage::get_song(&id_for_check).is_some())
        .await
        .map_err(|e| internal(e.to_string()))?;
    if !exists {
        return Err(not_found("השיר לא נמצא בספרייה."));
    }
    let job_id = song_agent::start_retry_song(song_agent::RetrySongRequest {
        song_id: id,
        guidance,
        karaoke_file,
        karaoke_url,
        singer_file,
        singer_url,
        pin_karaoke: None,
    })
    .map_err(bad_request)?;
    Ok(Json(json!({"job_id": job_id})))
}

async fn ai_prepare_active() -> Json<Value> {
    let batches = tokio::task::spawn_blocking(batch_prep::list_active_batches)
        .await
        .unwrap_or_default();
    Json(json!({
        "jobs": song_agent::active_jobs(),
        "batches": batches,
    }))
}

#[derive(Deserialize)]
struct PrepareBatchBody {
    items: Vec<batch_prep::BatchItemRequest>,
}

async fn parse_batch_start_request(req: Request) -> ApiResult<Vec<batch_prep::BatchItemRequest>> {
    let is_multipart = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|ct| ct.to_ascii_lowercase().starts_with("multipart/form-data"))
        .unwrap_or(false);

    if !is_multipart {
        let body = axum::body::to_bytes(req.into_body(), usize::MAX)
            .await
            .map_err(|e| bad_request(format!("שגיאה בקריאת הבקשה: {}", e)))?;
        let parsed: PrepareBatchBody = serde_json::from_slice(&body)
            .map_err(|e| bad_request(format!("בקשה לא תקינה: {}", e)))?;
        return Ok(parsed.items);
    }

    let mut multipart = Multipart::from_request(req, &())
        .await
        .map_err(|e| bad_request(e.to_string()))?;
    let mut items_json: Option<String> = None;
    let mut karaoke_files: std::collections::HashMap<usize, (Vec<u8>, String)> =
        std::collections::HashMap::new();
    let mut singer_files: std::collections::HashMap<usize, (Vec<u8>, String)> =
        std::collections::HashMap::new();

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| bad_request(e.to_string()))?
    {
        let name = field.name().unwrap_or("").to_string();
        if name == "items" {
            let text = field.text().await.map_err(|e| bad_request(e.to_string()))?;
            items_json = Some(text);
            continue;
        }
        let target = if let Some(idx_str) = name.strip_prefix("karaoke_file_") {
            idx_str.parse::<usize>().ok().map(|idx| (true, idx))
        } else if let Some(idx_str) = name.strip_prefix("singer_file_") {
            idx_str.parse::<usize>().ok().map(|idx| (false, idx))
        } else {
            None
        };
        let Some((is_karaoke, idx)) = target else {
            continue;
        };
        let filename = field.file_name().unwrap_or("").to_string();
        let data = field
            .bytes()
            .await
            .map_err(|e| bad_request(e.to_string()))?;
        if data.is_empty() {
            continue;
        }
        let ext = suffix(&filename);
        let ext = if ext.is_empty() {
            ".mp3".to_string()
        } else {
            ext
        };
        if is_karaoke {
            karaoke_files.insert(idx, (data.to_vec(), ext));
        } else {
            singer_files.insert(idx, (data.to_vec(), ext));
        }
    }

    let raw_items = items_json.ok_or_else(|| bad_request("חסרה רשימת שירים (items)."))?;
    let mut items: Vec<batch_prep::BatchItemRequest> = serde_json::from_str(&raw_items)
        .or_else(|_| serde_json::from_str::<PrepareBatchBody>(&raw_items).map(|b| b.items))
        .map_err(|e| bad_request(format!("רשימת שירים לא תקינה: {}", e)))?;

    for (idx, item) in items.iter_mut().enumerate() {
        if let Some(file) = karaoke_files.remove(&idx) {
            item.karaoke_file = Some(file);
        }
        if let Some(file) = singer_files.remove(&idx) {
            item.singer_file = Some(file);
        }
    }
    Ok(items)
}

async fn ai_prepare_batch_start(req: Request) -> ApiResult<Json<Value>> {
    let items = parse_batch_start_request(req).await?;
    let batch = batch_prep::start_batch(items).map_err(unprocessable)?;
    let batch_id = batch
        .get("batch_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok(Json(json!({ "batch_id": batch_id, "batch": batch })))
}

async fn ai_prepare_batch_active() -> Json<Value> {
    let batches = tokio::task::spawn_blocking(batch_prep::list_active_batches)
        .await
        .unwrap_or_default();
    Json(json!({ "batches": batches }))
}

async fn ai_prepare_batch_get(UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    tokio::task::spawn_blocking(move || batch_prep::get_batch(&id))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map(Json)
        .ok_or_else(|| not_found("רשימת ההכנה לא נמצאה"))
}

async fn ai_prepare_batch_pause(UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    batch_prep::pause_batch(&id).map(Json).map_err(bad_request)
}

async fn ai_prepare_batch_resume(UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    batch_prep::resume_batch(&id).map(Json).map_err(bad_request)
}

async fn ai_prepare_batch_cancel(UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    batch_prep::cancel_batch(&id).map(Json).map_err(bad_request)
}

async fn ai_prepare_batch_youtube_signin(UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    batch_prep::sign_in_and_resume(&id)
        .await
        .map(Json)
        .map_err(bad_request)
}

async fn ai_prepare_batch_retry_row(
    UrlPath((id, row_id)): UrlPath<(String, String)>,
) -> ApiResult<Json<Value>> {
    batch_prep::retry_row(&id, &row_id)
        .map(Json)
        .map_err(bad_request)
}

async fn song_agent_session(UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    if let Some(session) = agent_sessions::get(&id) {
        return Ok(Json(session.to_client_json()));
    }
    let id_for_read = id.clone();
    let Some(song) = tokio::task::spawn_blocking(move || storage::get_song(&id_for_read))
        .await
        .map_err(|e| internal(e.to_string()))?
    else {
        return Err(not_found("Song not found"));
    };
    let Some(status) = song.ai_review_status.clone() else {
        return Err(not_found("No active review session"));
    };
    let summary = song.ai_review_summary.unwrap_or_default();
    if let Some(details) = song.ai_review_details {
        return Ok(Json(details.to_client_json(&id, &status, &summary)));
    }
    Ok(Json(json!({
        "song_id": id,
        "last_run_id": Value::Null,
        "round_number": 1,
        "has_history": false,
        "review_status": status,
        "summary_he": summary,
        "issues_he": [],
        "suggested_user_actions_he": [],
        "notes_for_reviewer_he": [],
        "initial_lyrics": Value::Null,
        "latest_lyrics": Value::Null,
        "action_log": [],
        "tried_videos": [],
        "cost": Value::Null,
    })))
}

async fn approve_song_review(UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    let id_for_save = id.clone();
    let song = tokio::task::spawn_blocking(move || storage::approve_song_review(&id_for_save))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(|e| internal(e.to_string()))?
        .ok_or_else(|| not_found("Song not found"))?;
    agent_sessions::remove(&id);
    batch_prep::mark_song_approved(&id);
    Ok(Json(json!({"song": song.to_value()})))
}

async fn job_status(UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    jobs::status(&id)
        .map(Json)
        .ok_or_else(|| not_found("Job not found"))
}

async fn job_result(UrlPath(id): UrlPath<String>) -> ApiResult<Response> {
    let (bytes, content_type) =
        jobs::result_with_type(&id).ok_or_else(|| not_found("Job not finished"))?;
    Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(bytes))
        .map_err(|e| internal(e.to_string()))
}

fn file_mtime_not_newer(singer: &Path, transcript: &Path) -> bool {
    let Ok(s_time) = std::fs::metadata(singer).and_then(|m| m.modified()) else {
        return false;
    };
    let Ok(t_time) = std::fs::metadata(transcript).and_then(|m| m.modified()) else {
        return false;
    };
    s_time <= t_time
}

/// Automatic timing of the words. Form fields: `verses` (JSON list of verse texts); the singer version as the file
/// `singer_audio` or the saved song `song_id`; and, unless `karaoke_from_singer` is "1" (the karaoke audio was made from the
/// singer recording) or `same_timeline` is "1" (the singer sang along with the karaoke version in the studio, so the
/// recording starts where the karaoke audio does), the karaoke version as the file `karaoke_audio` or the saved song `song_id`. Optional `window_start` and
/// `window_end` (seconds on the karaoke timeline) limit the transcription to that piece, for timing a single verse again.
/// Optional `cached_transcript` (JSON) lets the server skip re-transcribing when the singer recording has not changed.
fn probe_audio_meta(path: &Path) -> (Option<String>, Option<u64>, Option<f64>) {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()));
    let bytes = std::fs::metadata(path).ok().map(|m| m.len());
    let raw_dur = audio::probe_duration(path);
    let duration = (raw_dur.is_finite() && raw_dur > 0.0).then_some(raw_dur);
    (ext, bytes, duration)
}

async fn ai_time_words(multipart: Multipart) -> ApiResult<Json<Value>> {
    let attempt_id = telemetry::new_attempt_id();
    let mut form = read_form(multipart, &["karaoke_audio", "singer_audio"]).await?;
    let song = Some(form.text("song_id"))
        .filter(|s| !s.is_empty())
        .and_then(|id| storage::get_song(&id));

    let opt_field = |form: &Form, key: &str| {
        let v = form.text(key);
        (!v.is_empty()).then_some(v)
    };
    let title_opt = opt_field(&form, "title").or_else(|| {
        song.as_ref()
            .and_then(|s| s.title.clone())
            .filter(|s| !s.is_empty())
    });
    let artist_opt = opt_field(&form, "artist").or_else(|| {
        song.as_ref()
            .and_then(|s| s.artist.clone())
            .filter(|s| !s.is_empty())
    });
    let karaoke_youtube_url = opt_field(&form, "karaoke_youtube_url").or_else(|| {
        song.as_ref()
            .and_then(|s| s.youtube_url.clone())
            .filter(|s| !s.is_empty())
    });
    let singer_youtube_url = opt_field(&form, "singer_youtube_url").or_else(|| {
        song.as_ref()
            .and_then(|s| s.singer_youtube_url.clone())
            .filter(|s| !s.is_empty())
    });
    let audio_mode = opt_field(&form, "audio_mode")
        .or_else(|| song.as_ref().and_then(|s| s.audio_mode().map(String::from)));
    let karaoke_from_singer = form.text("karaoke_from_singer") == "1";
    let same_timeline = form.text("same_timeline") == "1";
    let from_singer = karaoke_from_singer || same_timeline;
    let singer_recorded = form.text("singer_recorded") == "1"
        || same_timeline
        || song.as_ref().is_some_and(Song::singer_recorded);
    let audio_trim_start = song
        .as_ref()
        .and_then(|s| s.audio_trim_start)
        .filter(|v| v.is_finite());

    let number =
        |form: &Form, key: &str| form.text(key).parse::<f64>().ok().filter(|v| v.is_finite());
    let window = match (number(&form, "window_start"), number(&form, "window_end")) {
        (Some(from), Some(to)) if to > from => Some((from, to)),
        _ => None,
    };

    let mut req_ctx = telemetry::TimingRequestContext {
        attempt_id: attempt_id.clone(),
        parent_attempt_id: opt_field(&form, "parent_attempt_id"),
        song_id: opt_field(&form, "song_id"),
        title: title_opt.clone(),
        artist: artist_opt.clone(),
        verses: Vec::new(),
        audio_mode,
        same_timeline,
        karaoke_from_singer,
        singer_recorded,
        window,
        karaoke_youtube_url,
        singer_youtube_url,
        audio_trim_start,
        ..Default::default()
    };

    let record_validation_err = |ctx: &telemetry::TimingRequestContext, msg: &str| {
        let report = telemetry::TimingPipelineReport {
            error_stage: Some("validation".into()),
            error_message: Some(msg.to_string()),
            ..Default::default()
        };
        telemetry::record_timing_attempt(ctx, &report);
    };

    let verses_raw = match form.fields.get("verses").and_then(Value::as_str) {
        Some(v) => v,
        None => {
            record_validation_err(&req_ctx, "Field required: verses");
            return Err(unprocessable("Field required: verses"));
        }
    };
    let verses = match serde_json::from_str::<Value>(verses_raw)
        .ok()
        .and_then(|v| string_list(Some(&v)))
    {
        Some(v) => v,
        None => {
            record_validation_err(&req_ctx, "רשימת הבתים אינה תקינה");
            return Err(bad_request("רשימת הבתים אינה תקינה"));
        }
    };
    req_ctx.verses = verses.clone();

    let saved_path = |path_of: fn(&Song) -> &Option<String>| {
        song.as_ref()
            .and_then(|s| path_of(s).as_deref())
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
    };

    let work = tempfile::Builder::new()
        .prefix("singalong-timing-")
        .tempdir()
        .map_err(|e| internal(e.to_string()))?;
    let mut upload = |key: &str, stem: &str| -> ApiResult<Option<PathBuf>> {
        match form.audio(key) {
            Some((bytes, ext)) => {
                let path = work.path().join(format!("{}{}", stem, ext));
                std::fs::write(&path, bytes).map_err(|e| internal(e.to_string()))?;
                Ok(Some(path))
            }
            None => Ok(None),
        }
    };
    let uploaded_singer = upload("singer_audio", "singer")?;
    let singer_was_uploaded = uploaded_singer.is_some();
    let singer = match uploaded_singer.or_else(|| saved_path(|s| &s.singer_path)) {
        Some(p) => p,
        None => {
            record_validation_err(&req_ctx, "חסרה גרסת זמר. הוסף הקלטה עם שירה.");
            return Err(bad_request("חסרה גרסת זמר. הוסף הקלטה עם שירה."));
        }
    };
    let karaoke = if from_singer {
        None
    } else {
        match upload("karaoke_audio", "karaoke")?.or_else(|| saved_path(|s| &s.audio_path)) {
            Some(p) => Some(p),
            None => {
                let msg = "חסרה גרסת קריוקי. הוסף אותה, או בחר ביצירת קריוקי מגרסת הזמר.";
                record_validation_err(&req_ctx, msg);
                return Err(bad_request(msg));
            }
        }
    };

    let (s_ext, s_bytes, s_dur) = probe_audio_meta(&singer);
    req_ctx.singer_ext = s_ext;
    req_ctx.singer_bytes = s_bytes;
    req_ctx.singer_duration_sec = s_dur;
    if let Some(k_path) = karaoke.as_deref() {
        let (k_ext, k_bytes, k_dur) = probe_audio_meta(k_path);
        req_ctx.karaoke_ext = k_ext;
        req_ctx.karaoke_bytes = k_bytes;
        req_ctx.karaoke_duration_sec = k_dur;
    }

    let cached = form
        .fields
        .get("cached_transcript")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .map(|value| auto_timing::CachedTranscript {
            value,
            allow_legacy_match: false,
        })
        .or_else(|| {
            let s = song.as_ref()?;
            let value = storage::read_transcript(&s.id)?;
            let shared_timeline = s.shares_singer_timeline();
            let trimmed_recording = shared_timeline
                && (s.audio_trim_start() > 0.0 || s.has_full_audio.unwrap_or(false));
            let allow_legacy_match = !singer_was_uploaded
                && !trimmed_recording
                && file_mtime_not_newer(&singer, &storage::transcript_path(&s.id));
            Some(auto_timing::CachedTranscript {
                value,
                allow_legacy_match,
            })
        });
    let meta = auto_timing::SongMeta {
        title: title_opt.as_deref(),
        artist: artist_opt.as_deref(),
    };
    let timing_opts = if window.is_none() {
        let verse_hints = song
            .as_ref()
            .filter(|s| s.verses.len() == verses.len())
            .map(|s| {
                s.verses
                    .iter()
                    .zip(&verses)
                    .map(|(saved_v, cur_text)| {
                        if saved_v.text().trim() == cur_text.trim() {
                            let valid_align = saved_v
                                .alignment_text
                                .as_deref()
                                .filter(|a| {
                                    crate::scribe::validate_alignment_text(cur_text, a).is_ok()
                                })
                                .map(String::from);
                            crate::scribe::VerseAlignmentHint {
                                alignment_text: valid_align,
                                timing_mode: saved_v.timing_mode.clone(),
                            }
                        } else {
                            crate::scribe::VerseAlignmentHint::default()
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        auto_timing::TimingOptions {
            verse_hints,
            excluded_scribe_ranges: Vec::new(),
            offset_override: None,
        }
    } else {
        auto_timing::TimingOptions::default()
    };
    let (res, report) = auto_timing::time_song_with_options(
        &singer,
        karaoke.as_deref(),
        &verses,
        window,
        cached.as_ref(),
        meta,
        &timing_opts,
    )
    .await;
    telemetry::record_timing_attempt(&req_ctx, &report);
    match res {
        Ok(mut out) => {
            out.insert("attempt_id".into(), json!(attempt_id));
            Ok(dict_response(out))
        }
        Err(e) => Err(bad_request(e)),
    }
}

/// Layer 2 Gemini audio-vs-lyrics audit: called automatically by the studio right after `/api/ai/time-words` when
/// Layer 1 (`fa_health.mismatch_detected`) flags a mismatch, so the UI can show a live progress update while Gemini runs.
async fn ai_audit_lyrics(multipart: Multipart) -> ApiResult<Json<Value>> {
    let started = Instant::now();
    let mut form = read_form(multipart, &["singer_audio"]).await?;
    let attempt_id = {
        let v = form.text("attempt_id");
        if v.is_empty() {
            telemetry::new_attempt_id()
        } else {
            v
        }
    };
    let verses_raw = form
        .fields
        .get("verses")
        .and_then(Value::as_str)
        .ok_or_else(|| unprocessable("Field required: verses"))?;
    let verses = serde_json::from_str::<Value>(verses_raw)
        .ok()
        .and_then(|v| string_list(Some(&v)))
        .ok_or_else(|| bad_request("רשימת הבתים אינה תקינה"))?;
    let flagged_verses: Vec<usize> = form
        .fields
        .get("flagged_verses")
        .and_then(Value::as_str)
        .and_then(|s| serde_json::from_str::<Vec<usize>>(s).ok())
        .unwrap_or_default();
    let song = Some(form.text("song_id"))
        .filter(|s| !s.is_empty())
        .and_then(|id| storage::get_song(&id));

    let work = tempfile::Builder::new()
        .prefix("singalong-audit-")
        .tempdir()
        .map_err(|e| internal(e.to_string()))?;
    let uploaded_singer = match form.audio("singer_audio") {
        Some((bytes, ext)) => {
            let path = work.path().join(format!("singer{}", ext));
            std::fs::write(&path, bytes).map_err(|e| internal(e.to_string()))?;
            Some(path)
        }
        None => None,
    };
    let singer = uploaded_singer
        .or_else(|| {
            song.as_ref()
                .and_then(|s| s.singer_path.as_deref())
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
        })
        .ok_or_else(|| bad_request("חסרה גרסת זמר. הוסף הקלטה עם שירה."))?;

    let cached = form
        .fields
        .get("cached_transcript")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .or_else(|| song.as_ref().and_then(|s| storage::read_transcript(&s.id)))
        .map(|value| auto_timing::CachedTranscript {
            value,
            allow_legacy_match: false,
        });

    let title_field = form.text("title");
    let artist_field = form.text("artist");
    let title_opt = if !title_field.is_empty() {
        Some(title_field.as_str())
    } else {
        song.as_ref()
            .and_then(|s| s.title.as_deref())
            .filter(|s| !s.is_empty())
    };
    let artist_opt = if !artist_field.is_empty() {
        Some(artist_field.as_str())
    } else {
        song.as_ref()
            .and_then(|s| s.artist.as_deref())
            .filter(|s| !s.is_empty())
    };
    let karaoke_url_field = form.text("karaoke_youtube_url");
    let singer_url_field = form.text("singer_youtube_url");
    let karaoke_url = if !karaoke_url_field.is_empty() {
        Some(karaoke_url_field.as_str())
    } else {
        song.as_ref()
            .and_then(|s| s.youtube_url.as_deref())
            .filter(|s| !s.is_empty())
    };
    let singer_url = if !singer_url_field.is_empty() {
        Some(singer_url_field.as_str())
    } else {
        song.as_ref()
            .and_then(|s| s.singer_youtube_url.as_deref())
            .filter(|s| !s.is_empty())
    };
    let meta = auto_timing::SongMeta {
        title: title_opt,
        artist: artist_opt,
    };
    let res =
        auto_timing::audit_song_lyrics(&singer, &verses, &flagged_verses, cached.as_ref(), meta)
            .await;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    telemetry::record_lyrics_audit(
        &attempt_id,
        title_opt,
        artist_opt,
        karaoke_url,
        singer_url,
        &flagged_verses,
        elapsed_ms,
        res.as_ref().map_err(String::as_str),
    );
    res.map(dict_response).map_err(bad_request)
}

#[derive(Deserialize)]
struct TelemetryEventBody {
    #[serde(default)]
    event_type: Option<String>,
    #[serde(default)]
    attempt_id: Option<String>,
    #[serde(default)]
    feedback_kind: Option<String>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    song_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    artist: Option<String>,
    #[serde(default)]
    audio_mode: Option<String>,
    #[serde(default)]
    theme: Option<String>,
    #[serde(default)]
    has_word_timing: Option<bool>,
    #[serde(default)]
    singer_recorded: Option<bool>,
    #[serde(default)]
    duration_sec: Option<f64>,
    #[serde(default)]
    song_count: Option<usize>,
    #[serde(default)]
    changed_count: Option<usize>,
    #[serde(default)]
    manual_word_edits: Option<usize>,
    #[serde(default)]
    manual_verse_edits: Option<usize>,
    #[serde(default)]
    cleared_verses: Option<usize>,
    #[serde(default)]
    median_edit_delta_ms: Option<f64>,
    #[serde(default)]
    autosave_errors: Option<usize>,
    #[serde(default)]
    error_stage: Option<String>,
    #[serde(default)]
    error_message: Option<String>,
    #[serde(default)]
    karaoke_youtube_url: Option<String>,
    #[serde(default)]
    singer_youtube_url: Option<String>,
    #[serde(default)]
    detail: Option<Value>,
}

/// Seamless fire-and-forget endpoint for post-timing overrides and structured frontend lifecycle/diagnostic events.
/// Also accepts `navigator.sendBeacon` payloads seamlessly.
async fn telemetry_event(body: axum::body::Bytes) -> Json<Value> {
    if let Ok(req) = serde_json::from_slice::<TelemetryEventBody>(&body) {
        if let Some(kind) = req.feedback_kind.as_deref() {
            if telemetry::ALLOWED_FEEDBACK_KINDS.contains(&kind) {
                let attempt_id = req
                    .attempt_id
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(telemetry::new_attempt_id);
                telemetry::record_timing_feedback(
                    &attempt_id,
                    kind,
                    req.song_id.as_deref(),
                    req.title.as_deref(),
                    req.artist.as_deref(),
                    req.karaoke_youtube_url.as_deref(),
                    req.singer_youtube_url.as_deref(),
                    req.detail.as_ref(),
                );
            }
        } else if let Some(ev_type) = req.event_type {
            telemetry::record_frontend_event(&telemetry::FrontendEventInput {
                event_type: ev_type,
                attempt_id: req.attempt_id,
                action: req.action,
                status: req.status,
                song_id: req.song_id,
                title: req.title,
                artist: req.artist,
                audio_mode: req.audio_mode,
                theme: req.theme,
                has_word_timing: req.has_word_timing,
                singer_recorded: req.singer_recorded,
                duration_sec: req.duration_sec,
                song_count: req.song_count,
                changed_count: req.changed_count,
                manual_word_edits: req.manual_word_edits,
                manual_verse_edits: req.manual_verse_edits,
                cleared_verses: req.cleared_verses,
                median_edit_delta_ms: req.median_edit_delta_ms,
                autosave_errors: req.autosave_errors,
                error_stage: req.error_stage,
                error_message: req.error_message,
                detail: req.detail,
            });
        }
    }
    Json(json!({"ok": true}))
}

// ---------------------------------------------------------------- performances

async fn list_performances() -> Json<Value> {
    Json(Value::Array(
        storage::list_performances()
            .into_iter()
            .map(Value::Object)
            .collect(),
    ))
}

async fn get_performance(UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    storage::get_performance(&id)
        .map(dict_response)
        .ok_or_else(|| not_found("Performance not found"))
}

async fn save_performance(body: axum::body::Bytes) -> ApiResult<Json<Value>> {
    let perf = parse_body(&body)?;
    let (saved, song_count, video_song_count) = tokio::task::spawn_blocking(move || {
        storage::save_performance(perf).map(|saved| {
            let songs = storage::performance_songs(&saved);
            let total = songs.len();
            let videos = songs.iter().filter(|s| s.is_video()).count();
            (saved, total, videos)
        })
    })
    .await
    .map_err(|e| internal(e.to_string()))?
    .map_err(|e| internal(e.to_string()))?;
    telemetry::record_performance_saved(song_count, video_song_count);
    Ok(dict_response(saved))
}

async fn delete_performance(UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    if storage::delete_performance(&id) {
        Ok(Json(json!({"status": "deleted", "id": id})))
    } else {
        Err(not_found("Performance not found"))
    }
}

// ---------------------------------------------------------------- exports

/// A boolean as pydantic read it: true/false, 0/1, or strings such as "yes", "off", "true".
fn py_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => match n.as_f64()? {
            1.0 => Some(true),
            0.0 => Some(false),
            _ => None,
        },
        Value::String(s) => match s.trim().to_lowercase().as_str() {
            "1" | "t" | "true" | "y" | "yes" | "on" => Some(true),
            "0" | "f" | "false" | "n" | "no" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn opt_id(body: &Dict, key: &str) -> Option<String> {
    body.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// The song's id, or `default` for a song stored without one
fn song_id_or<'a>(song: &'a Song, default: &'a str) -> &'a str {
    if song.id.is_empty() {
        default
    } else {
        &song.id
    }
}

fn file_name_of(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

async fn export_pptx(body: axum::body::Bytes) -> ApiResult<Json<Value>> {
    let started = Instant::now();
    let body = parse_body(&body)?;
    // Each song with audio waits for a click on its title slide (on unless turned off)
    let wait_for_click = match body.get("wait_for_click") {
        None => true,
        Some(v) => py_bool(v)
            .ok_or_else(|| unprocessable("Input should be a valid boolean: wait_for_click"))?,
    };
    // Words of timed verses are colored in as they are sung (on unless turned off)
    let word_animation = match body.get("word_animation") {
        None => true,
        Some(v) => py_bool(v)
            .ok_or_else(|| unprocessable("Input should be a valid boolean: word_animation"))?,
    };
    let (items, prefix, theme, export_target): (
        Vec<slides::ResolvedItem>,
        String,
        Option<Dict>,
        &'static str,
    );
    if let Some(pid) = opt_id(&body, "performance_id") {
        let perf =
            storage::get_performance(&pid).ok_or_else(|| not_found("Performance not found"))?;
        items = slides::resolve_performance_items(&perf);
        prefix = py::get_str(&perf, "id", "performance").to_string();
        theme = Some(perf);
        export_target = "performance";
    } else if let Some(sid) = opt_id(&body, "song_id") {
        let song = storage::get_song(&sid).ok_or_else(|| not_found("Song not found"))?;
        prefix = song_id_or(&song, "song").to_string();
        items = vec![slides::ResolvedItem::Song { song, hida: None }];
        theme = None;
        export_target = "song";
    } else {
        return Err(bad_request("Provide either performance_id or song_id"));
    }
    if items.is_empty() {
        return Err(bad_request("No songs or slides to export"));
    }
    let songs_only: Vec<&Song> = items
        .iter()
        .filter_map(|it| match it {
            slides::ResolvedItem::Song { song, .. } => Some(song),
            _ => None,
        })
        .collect();
    let count = songs_only.len();
    let video_song_count = songs_only.iter().filter(|s| s.is_video()).count();
    let total_duration: f64 = songs_only.iter().filter_map(|s| s.duration).sum();
    let single = (export_target == "song")
        .then(|| songs_only.first().map(|s| (*s).clone()))
        .flatten();
    let res = tokio::task::spawn_blocking(move || {
        pptx::generate_presentation_items(
            &items,
            &prefix,
            theme.as_ref(),
            wait_for_click,
            word_animation,
        )
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r);

    let mut report = telemetry::ExportJobReport {
        export_format: "pptx",
        export_target,
        song_id: single.as_ref().map(|s| s.id.clone()),
        title: single.as_ref().and_then(|s| s.title.clone()),
        artist: single.as_ref().and_then(|s| s.artist.clone()),
        theme: single.as_ref().map(telemetry::song_theme_name),
        audio_mode: single.as_ref().and_then(telemetry::song_audio_mode),
        has_word_timing: single.as_ref().map(telemetry::song_has_word_timing),
        song_count: count,
        video_song_count,
        duration_sec: (total_duration > 0.0).then_some(total_duration),
        word_animation: Some(word_animation),
        wait_for_click: Some(wait_for_click),
        font_fallback: crate::text_fit::using_fallback_font(),
        latency_ms: started.elapsed().as_millis() as u64,
        ..Default::default()
    };
    let path = match res {
        Ok(p) => {
            report.output_bytes = std::fs::metadata(&p).ok().map(|m| m.len());
            telemetry::record_export_job(&report);
            p
        }
        Err(err) => {
            report.error_stage = Some("export_pptx".into());
            report.error_message = Some(err.clone());
            telemetry::record_export_job(&report);
            return Err(internal(err));
        }
    };
    let filename = file_name_of(&path);
    Ok(Json(json!({
        "success": true,
        "filename": filename,
        "download_url": format!("/api/downloads/presentations/{}", filename),
        "song_count": count,
    })))
}

/// Progress of running video exports by the id the page chose, so the page can poll while the export request is open.
fn export_progress() -> &'static std::sync::Mutex<std::collections::HashMap<String, video::Progress>>
{
    static MAP: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, video::Progress>>,
    > = std::sync::OnceLock::new();
    MAP.get_or_init(Default::default)
}

/// Removes an export's progress entry when the export ends, however it ends.
struct ProgressGuard(Option<String>);

impl Drop for ProgressGuard {
    fn drop(&mut self) {
        if let Some(id) = &self.0 {
            export_progress()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(id);
        }
    }
}

async fn export_video_progress(UrlPath(id): UrlPath<String>) -> Json<Value> {
    let found = export_progress()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .cloned();
    match found {
        Some(p) => Json(
            json!({ "progress": p.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1000.0 }),
        ),
        None => Json(json!({ "progress": null })),
    }
}

async fn export_video(body: axum::body::Bytes) -> ApiResult<Json<Value>> {
    let started = Instant::now();
    let body = parse_body(&body)?;
    let progress = video::Progress::default();
    let progress_id = opt_id(&body, "progress_id");
    if let Some(id) = &progress_id {
        export_progress()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), progress.clone());
    }
    let _guard = ProgressGuard(progress_id);
    let progress = Some(progress);
    // Frames per second; left out (or null, which older clients sent for a variable frame rate): the default.
    let requested = match body.get("frame_rate") {
        None | Some(Value::Null) => video::DEFAULT_FRAME_RATE,
        Some(v) => py::float(v)
            .ok_or_else(|| unprocessable("Input should be a valid number: frame_rate"))?,
    };
    let frame_rate = video::check_frame_rate(requested).map_err(bad_request)?;
    let opt_dur = |key: &str, default: f64| -> ApiResult<f64> {
        match body.get(key) {
            None | Some(Value::Null) => Ok(default),
            Some(v) => {
                let sec = py::float(v).ok_or_else(|| {
                    unprocessable(format!("Input should be a valid number: {}", key))
                })?;
                if (ui_settings::SLIDE_SEC_MIN..=ui_settings::SLIDE_SEC_MAX).contains(&sec) {
                    Ok(sec)
                } else {
                    Err(bad_request(format!(
                        "{} must be between {} and {} seconds",
                        key,
                        ui_settings::SLIDE_SEC_MIN,
                        ui_settings::SLIDE_SEC_MAX
                    )))
                }
            }
        }
    };
    let slide_durations = slides::VideoSlideDurations {
        hida_question_sec: opt_dur("hida_question_sec", slides::DEFAULT_HIDA_QUESTION_SEC)?,
        hida_answer_sec: opt_dur("hida_answer_sec", slides::DEFAULT_HIDA_ANSWER_SEC)?,
        custom_slide_sec: opt_dur("custom_slide_sec", slides::DEFAULT_CUSTOM_SLIDE_SEC)?,
    };

    if let Some(pid) = opt_id(&body, "performance_id") {
        let perf =
            storage::get_performance(&pid).ok_or_else(|| not_found("Performance not found"))?;
        let items = slides::resolve_performance_items(&perf);
        if items.is_empty() {
            return Err(bad_request("Performance contains no songs or slides"));
        }
        let songs_only: Vec<&Song> = items
            .iter()
            .filter_map(|it| match it {
                slides::ResolvedItem::Song { song, .. } => Some(song),
                _ => None,
            })
            .collect();
        let (prefix, perf_title, count) = (
            py::get_str(&perf, "id", "performance").to_string(),
            perf.get("title").cloned().unwrap_or(Value::Null),
            songs_only.len(),
        );
        let video_song_count = songs_only.iter().filter(|s| s.is_video()).count();
        let total_duration: f64 = songs_only.iter().filter_map(|s| s.duration).sum();
        let res = tokio::task::spawn_blocking(move || {
            video::generate_performance_video_items(
                &items,
                &prefix,
                Some(&perf),
                frame_rate,
                slide_durations,
                progress,
            )
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);

        let mut report = telemetry::ExportJobReport {
            export_format: "video",
            export_target: "performance",
            song_count: count,
            video_song_count,
            duration_sec: (total_duration > 0.0).then_some(total_duration),
            frame_rate: Some(frame_rate),
            font_fallback: crate::text_fit::using_fallback_font(),
            latency_ms: started.elapsed().as_millis() as u64,
            ..Default::default()
        };
        let path = match res {
            Ok(p) => {
                report.output_bytes = std::fs::metadata(&p).ok().map(|m| m.len());
                telemetry::record_export_job(&report);
                p
            }
            Err(err) => {
                report.error_stage = Some("export_video".into());
                report.error_message = Some(err.clone());
                telemetry::record_export_job(&report);
                return Err(internal(err));
            }
        };
        let filename = file_name_of(&path);
        Ok(Json(json!({
            "success": true,
            "filename": filename,
            "download_url": format!("/api/downloads/videos/{}", filename),
            "title": perf_title,
            "song_count": count,
        })))
    } else if let Some(sid) = opt_id(&body, "song_id") {
        let song = storage::get_song(&sid).ok_or_else(|| not_found("Song not found"))?;
        let song_title = song.title.clone().map_or(Value::Null, Value::String);
        let prefix = song_id_or(&song, "karaoke").to_string();
        let mut report = telemetry::ExportJobReport {
            export_format: "video",
            export_target: "song",
            song_id: Some(song.id.clone()),
            title: song.title.clone(),
            artist: song.artist.clone(),
            theme: Some(telemetry::song_theme_name(&song)),
            audio_mode: telemetry::song_audio_mode(&song),
            has_word_timing: Some(telemetry::song_has_word_timing(&song)),
            song_count: 1,
            video_song_count: usize::from(song.is_video()),
            duration_sec: song.duration,
            frame_rate: Some(frame_rate),
            font_fallback: crate::text_fit::using_fallback_font(),
            ..Default::default()
        };
        let res = tokio::task::spawn_blocking(move || {
            video::generate_karaoke_video(&song, &prefix, None, frame_rate, progress)
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
        report.latency_ms = started.elapsed().as_millis() as u64;
        let path = match res {
            Ok(p) => {
                report.output_bytes = std::fs::metadata(&p).ok().map(|m| m.len());
                telemetry::record_export_job(&report);
                p
            }
            Err(err) => {
                report.error_stage = Some("export_video".into());
                report.error_message = Some(err.clone());
                telemetry::record_export_job(&report);
                return Err(internal(err));
            }
        };
        let filename = file_name_of(&path);
        Ok(Json(json!({
            "success": true,
            "filename": filename,
            "download_url": format!("/api/downloads/videos/{}", filename),
            "song_title": song_title,
        })))
    } else {
        Err(bad_request("Provide either song_id or performance_id"))
    }
}

async fn download_file(
    UrlPath((folder, filename)): UrlPath<(String, String)>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let (target, media_type) = match folder.as_str() {
        "presentations" => (
            paths().presentations.join(&filename),
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        ),
        "videos" => (paths().videos.join(&filename), "video/mp4"),
        _ => return Err(bad_request("Invalid folder")),
    };
    if !target.exists() {
        return Err(not_found("File not found"));
    }
    file_response(&target, media_type, Some(&filename), &headers).await
}

// ---------------------------------------------------------------- static UI

fn mime_for(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        _ => "application/octet-stream",
    }
}

fn no_cache(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

async fn static_file(UrlPath(path): UrlPath<String>) -> Response {
    match static_asset(&path) {
        Some(file) => no_cache(
            (
                [(header::CONTENT_TYPE, mime_for(&path))],
                file.data.into_owned(),
            )
                .into_response(),
        ),
        None => {
            no_cache((StatusCode::NOT_FOUND, Json(json!({"detail": "Not Found"}))).into_response())
        }
    }
}

// ---------------------------------------------------------------- UI settings

async fn get_ui_settings() -> Json<Value> {
    Json(Value::Object(
        tokio::task::spawn_blocking(ui_settings::load)
            .await
            .unwrap_or_default(),
    ))
}

/// Merge the given settings into the saved ones; answers with all saved settings.
async fn put_ui_settings(body: axum::body::Bytes) -> ApiResult<Json<Value>> {
    let changes = parse_body(&body)?;
    let saved = tokio::task::spawn_blocking(move || ui_settings::update(changes))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(unprocessable)?;
    Ok(Json(Value::Object(saved)))
}

// ---------------------------------------------------------------- Google Colab GPU

async fn colab_status() -> Json<Value> {
    Json(crate::colab::status_json())
}

async fn colab_save_client(body: axum::body::Bytes) -> ApiResult<Json<Value>> {
    let raw_text = std::str::from_utf8(&body)
        .map_err(|_| bad_request("קובץ ההגדרות אינו בפורמט UTF-8 תקין."))?;
    let val: Value =
        serde_json::from_str(raw_text).map_err(|_| bad_request("קובץ ה-JSON אינו תקין."))?;
    let (client_json, project_override) =
        if let Some(inner) = val.get("client_json").and_then(Value::as_str) {
            (
                inner.to_string(),
                val.get("project_id")
                    .and_then(Value::as_str)
                    .map(String::from),
            )
        } else {
            (raw_text.to_string(), None)
        };
    let cfg = crate::colab_auth::parse_client_json(&client_json, project_override.as_deref())
        .map_err(bad_request)?;
    tokio::task::spawn_blocking(move || crate::colab_auth::save_client_config(&cfg))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(internal)?;
    crate::live_events::publish(crate::live_events::LiveEvent::ColabStatusChanged);
    Ok(Json(crate::colab::status_json()))
}

async fn colab_connect() -> ApiResult<Json<Value>> {
    let auth_url = crate::colab_auth::start_connect_flow()
        .await
        .map_err(bad_request)?;
    crate::live_events::publish(crate::live_events::LiveEvent::ColabStatusChanged);
    Ok(Json(json!({
        "auth_url": auth_url,
        "status": crate::colab::status_json(),
    })))
}

async fn colab_disconnect() -> Json<Value> {
    crate::colab::stop_now().await;
    crate::colab_auth::disconnect();
    crate::live_events::publish(crate::live_events::LiveEvent::ColabStatusChanged);
    Json(crate::colab::status_json())
}

async fn colab_stop() -> Json<Value> {
    crate::colab::stop_now().await;
    Json(crate::colab::status_json())
}

/// The page's <html> tag carries the default theme; serving it with the saved one means the first paint is right.
const HTML_TAG_DEFAULT_THEME: &str = r#"<html lang="he" dir="rtl" data-theme="original">"#;

async fn index() -> Response {
    let Some(file) = Assets::get("index.html") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut html = String::from_utf8_lossy(&file.data).into_owned();
    let theme = tokio::task::spawn_blocking(ui_settings::theme)
        .await
        .unwrap_or_else(|_| ui_settings::DEFAULT_THEME.into());
    // `theme` is one of the fixed names (ui_settings validates what it reads), so it is safe in an attribute
    html = html.replacen(
        HTML_TAG_DEFAULT_THEME,
        &HTML_TAG_DEFAULT_THEME.replace("original", &theme),
        1,
    );
    // Put each asset's last-modified time in its address, so a changed file is always fetched fresh
    for asset in ["css/style.css", "js/main.js"] {
        let version = static_asset(asset)
            .and_then(|f| f.metadata.last_modified())
            .unwrap_or(0);
        html = html.replace(
            &format!("/static/{}", asset),
            &format!("/static/{}?v={}", asset, version),
        );
    }
    no_cache(([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response())
}

/// CORS as the Python app configured it: everything allowed.
async fn cors(request: Request, next: Next) -> Response {
    let preflight = request.method() == axum::http::Method::OPTIONS;
    let origin = request.headers().get(header::ORIGIN).cloned();
    let mut response = if preflight {
        StatusCode::OK.into_response()
    } else {
        next.run(request).await
    };
    let h = response.headers_mut();
    if let Some(origin) = origin {
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        h.insert(
            header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
        h.insert(header::VARY, HeaderValue::from_static("Origin"));
    }
    if preflight {
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("DELETE, GET, HEAD, OPTIONS, PATCH, POST, PUT"),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("*"),
        );
    }
    response
}

/// Everything the server offers; `extra` lets the desktop app add its own routes.
pub fn router(extra: Option<Router>) -> Router {
    let mut app = Router::new()
        .route("/api/songs", get(list_songs).post(save_song))
        .route("/api/songs/import-video", post(import_video_start))
        .route("/api/songs/import-csv", post(import_csv_start))
        .route("/api/songs/import-csv/active", get(import_csv_active))
        .route("/api/songs/{id}", get(get_song).delete(delete_song))
        .route("/api/songs/{id}/audio", get(song_audio))
        .route("/api/songs/{id}/audio-full", get(song_full_audio))
        .route("/api/songs/{id}/singer", get(song_singer))
        .route("/api/songs/{id}/video", get(song_video))
        .route("/api/songs/{id}/video-audio", get(song_video_audio))
        .route("/api/songs/{id}/bpm", put(set_song_bpm))
        .route("/api/songs/{id}/pitch", put(set_song_pitch))
        .route("/api/songs/{id}/lrc", get(song_lrc))
        .route("/api/songs/{id}/background", get(song_background))
        .route(
            "/api/songs/{id}/hida-image/{filename}",
            get(song_hida_image),
        )
        .route("/api/slides", get(list_slides).post(save_slide))
        .route("/api/slides/auto-order", put(update_slide_auto_order))
        .route("/api/slides/{id}", get(get_slide).delete(delete_slide))
        .route("/api/slides/{id}/image", get(slide_image))
        .route("/api/slides/{id}/audio", get(slide_audio))
        .route("/api/slides/{id}/video", get(slide_video))
        .route("/api/slides/{id}/thumbnail", get(slide_thumbnail))
        .route("/api/songs/{id}/transcript", get(song_transcript))
        .route("/api/songs/{id}/agent-session", get(song_agent_session))
        .route("/api/songs/{id}/approve-review", post(approve_song_review))
        .route(
            "/api/songs/{id}/forced-alignment-review",
            get(song_forced_alignment_review),
        )
        .route("/api/ai/prepare-song", post(ai_prepare_song))
        .route("/api/ai/prepare-song/active", get(ai_prepare_active))
        .route("/api/ai/prepare-song/{id}/retry", post(ai_retry_song))
        .route("/api/ai/prepare-batch", post(ai_prepare_batch_start))
        .route("/api/ai/prepare-batch/active", get(ai_prepare_batch_active))
        .route("/api/ai/prepare-batch/{id}", get(ai_prepare_batch_get))
        .route(
            "/api/ai/prepare-batch/{id}/pause",
            post(ai_prepare_batch_pause),
        )
        .route(
            "/api/ai/prepare-batch/{id}/resume",
            post(ai_prepare_batch_resume),
        )
        .route(
            "/api/ai/prepare-batch/{id}/cancel",
            post(ai_prepare_batch_cancel),
        )
        .route(
            "/api/ai/prepare-batch/{id}/youtube-signin",
            post(ai_prepare_batch_youtube_signin),
        )
        .route(
            "/api/ai/prepare-batch/{id}/rows/{row_id}/retry",
            post(ai_prepare_batch_retry_row),
        )
        .route("/api/ai/generate-background", post(ai_generate_background))
        .route("/api/audio/from-url", post(audio_from_url))
        .route("/api/audio/pitch-shift", post(audio_pitch_shift))
        .route("/api/find-artists", get(find_artists))
        .route("/api/ai/find-lyrics", post(ai_find_lyrics))
        .route("/api/ai/find-karaoke", post(ai_find_karaoke))
        .route("/api/ai/find-singer", post(ai_find_singer))
        .route("/api/ai/time-words", post(ai_time_words))
        .route("/api/ai/audit-lyrics", post(ai_audit_lyrics))
        .route("/api/telemetry/event", post(telemetry_event))
        .route("/api/audio/remove-vocals", post(remove_vocals_start))
        .route("/api/jobs/{id}", get(job_status))
        .route("/api/jobs/{id}/result", get(job_result))
        .route("/api/jobs/{id}/cancel", post(job_cancel))
        .route(
            "/api/performances",
            get(list_performances).post(save_performance),
        )
        .route(
            "/api/performances/{id}",
            get(get_performance).delete(delete_performance),
        )
        .route("/api/export/pptx", post(export_pptx))
        .route("/api/export/video", post(export_video))
        .route(
            "/api/export/video/progress/{id}",
            get(export_video_progress),
        )
        .route("/api/downloads/{folder}/{filename}", get(download_file))
        .route(
            "/api/ui-settings",
            get(get_ui_settings).put(put_ui_settings),
        )
        .route("/api/colab/status", get(colab_status))
        .route("/api/colab/client", post(colab_save_client))
        .route("/api/colab/connect", post(colab_connect))
        .route("/api/colab/disconnect", post(colab_disconnect))
        .route("/api/colab/stop", post(colab_stop))
        .route("/api/events", get(crate::live_events::sse_handler))
        .route("/static/{*path}", get(static_file))
        .route("/", get(index));
    if let Some(extra) = extra {
        app = app.merge(extra);
    }
    app.layer(DefaultBodyLimit::disable())
        .layer(middleware::from_fn(cors))
}

/// Create the folders and the sample songs (the Python app's startup event), and drop the last run's exports.
pub fn startup() {
    crate::config::ensure_dirs();
    crate::config::clear_exports();
    sample::seed_sample_data_if_empty();
    // Songs saved before the tempo was kept get theirs in the background
    std::thread::spawn(crate::bpm::enqueue_missing);
    crate::telemetry::start_background_uploader();
    std::thread::spawn(emit_session_start_telemetry);
}

fn emit_session_start_telemetry() {
    let songs = storage::list_songs(None);
    let perfs = storage::list_performances();
    let mut video_song_count = 0usize;
    let mut timed_song_count = 0usize;
    let mut themes = std::collections::BTreeMap::<String, usize>::new();
    let mut audio_modes = std::collections::BTreeMap::<String, usize>::new();
    for s in &songs {
        if s.is_video() {
            video_song_count += 1;
        }
        if telemetry::song_has_word_timing(s) || s.verses.iter().any(|v| v.is_timed()) {
            timed_song_count += 1;
        }
        *themes.entry(telemetry::song_theme_name(s)).or_insert(0) += 1;
        let mode = telemetry::song_audio_mode(s).unwrap_or_else(|| {
            if s.is_video() {
                "video".into()
            } else {
                "two_versions".into()
            }
        });
        *audio_modes.entry(mode).or_insert(0) += 1;
    }
    let updated_from_sha = crate::update::updated_from_sha();
    if let Some(from_sha) = updated_from_sha.clone() {
        telemetry::record_app_update(&telemetry::AppUpdateReport {
            action: "relaunch_complete",
            status: "ok",
            from_sha: Some(from_sha),
            ..Default::default()
        });
    }
    let has_cookies_txt = crate::config::try_paths()
        .map(|p| p.home.join("cookies.txt").is_file())
        .unwrap_or(false);
    telemetry::record_app_session_start(&telemetry::AppSessionStartReport {
        song_count: songs.len(),
        video_song_count,
        timed_song_count,
        performance_count: perfs.len(),
        has_elevenlabs_key: crate::config::api_key(&["ELEVENLABS_API_KEY", "XI_API_KEY"]).is_some(),
        has_gemini_key: crate::config::api_key(&["GOOGLE_AI_API_KEY", "GEMINI_API_KEY"]).is_some(),
        has_youtube_key: crate::config::api_key(&karaoke_search::API_KEY_VARS).is_some(),
        has_cookies_txt,
        updated_from_sha,
        detail: Some(json!({
            "themes": themes,
            "audio_modes": audio_modes,
        })),
    });
}

/// Serve on an address until the process ends.
pub async fn serve(
    listener: tokio::net::TcpListener,
    extra: Option<Router>,
) -> std::io::Result<()> {
    axum::serve(listener, router(extra)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(path: &str) -> String {
        let file = static_asset(path).unwrap_or_else(|| panic!("/static/{} is not served", path));
        String::from_utf8(file.data.into_owned()).unwrap()
    }

    #[test]
    fn the_page_loads_the_compiled_entry_script() {
        let page = text("index.html");
        assert!(page.contains(r#"<script type="module" src="/static/js/main.js"></script>"#));
        assert!(text("css/style.css").contains("--bg"));
        assert!(text("js/main.js").contains("DOMContentLoaded"));
        assert!(static_asset("js/nope.js").is_none());
    }

    /// A module that imports a file the build did not produce would leave the page blank
    #[test]
    fn every_script_the_page_imports_is_served() {
        let mut seen = vec!["main.js".to_string()];
        let mut next = 0;
        while next < seen.len() {
            let name = seen[next].clone();
            next += 1;
            let script = text(&format!("js/{}", name));
            for line in script.lines().filter(|l| l.starts_with("import ")) {
                let Some(from) = line.rsplit(" from ").next() else {
                    continue;
                };
                let path = from.trim().trim_end_matches(';').trim_matches('"');
                let Some(module) = path.strip_prefix("./") else {
                    continue;
                };
                assert!(
                    static_asset(&format!("js/{}", module)).is_some(),
                    "{} imports ./{}, which is not served",
                    name,
                    module
                );
                if !seen.iter().any(|s| s == module) {
                    seen.push(module.to_string());
                }
            }
        }
        // The page is made of many small modules
        assert!(seen.len() > 20, "{:?}", seen);
    }

    fn test_wav(seconds: f64) -> AudioFile {
        let samples = vec![0.1f32; (seconds * crate::sync::RATE as f64) as usize];
        (crate::sync::wav_clip(&samples, 0.0, seconds), ".wav".into())
    }

    fn mp3_duration(file: &AudioFile) -> f64 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("out{}", file.1));
        std::fs::write(&path, &file.0).unwrap();
        audio::probe_duration(&path)
    }

    #[test]
    fn plan_audio_cuts_singer_directly_when_no_karaoke_exists_yet() {
        let mut song = Song {
            audio_mode: Some("singer_only".into()),
            ..Default::default()
        };
        let mut audio: Option<AudioFile> = None;
        let mut singer: Option<AudioFile> = Some(test_wav(12.0));
        let req = AudioRequest {
            trim_to: None,
            restore_full: false,
            cut_from: 2.0,
            cut_to: Some(9.0),
            cut_target_singer: true,
        };
        let plan = plan_audio(&mut song, &mut audio, &mut singer, &req).unwrap();
        assert!(plan.singer_cut);
        assert_eq!(plan.cut_from, 2.0);
        assert!(audio.is_none());
        let cut_singer = singer.as_ref().unwrap();
        assert_eq!(cut_singer.1, ".mp3");
        let dur = mp3_duration(cut_singer);
        assert!((dur - 7.0).abs() < 0.25, "expected ~7s, got {}", dur);
        assert_eq!(song.duration, Some(7.0));
        assert_eq!(song.audio_trim_start, None);
        assert!(song.extra.is_empty());
    }

    #[test]
    fn plan_audio_cuts_derived_karaoke_and_singer_together_for_start_and_end_cuts() {
        let mut song = Song {
            audio_mode: Some("singer_only".into()),
            karaoke_from_singer: Some(true),
            ..Default::default()
        };
        let mut audio: Option<AudioFile> = Some(test_wav(12.0));
        let mut singer: Option<AudioFile> = Some(test_wav(12.0));
        let req = AudioRequest {
            trim_to: None,
            restore_full: false,
            cut_from: 3.0,
            cut_to: Some(10.0),
            cut_target_singer: false,
        };
        let plan = plan_audio(&mut song, &mut audio, &mut singer, &req).unwrap();
        assert!(plan.singer_cut);
        assert_eq!(song.audio_trim_start, Some(3.0));
        assert!(song.extra.is_empty());
        let k_dur = mp3_duration(audio.as_ref().unwrap());
        let s_dur = mp3_duration(singer.as_ref().unwrap());
        assert!((k_dur - 7.0).abs() < 0.25, "karaoke dur={}", k_dur);
        assert!((s_dur - 7.0).abs() < 0.25, "singer dur={}", s_dur);
    }

    #[test]
    fn plan_audio_cuts_recorded_singer_on_end_only_cut() {
        let mut song = Song {
            audio_mode: Some("two_versions".into()),
            singer_recorded: Some(true),
            ..Default::default()
        };
        let mut audio: Option<AudioFile> = Some(test_wav(12.0));
        let mut singer: Option<AudioFile> = Some(test_wav(12.0));
        let req = AudioRequest {
            trim_to: None,
            restore_full: false,
            cut_from: 0.0,
            cut_to: Some(7.0),
            cut_target_singer: false,
        };
        let plan = plan_audio(&mut song, &mut audio, &mut singer, &req).unwrap();
        assert!(plan.singer_cut);
        assert_eq!(song.audio_trim_start, None);
        assert!(song.extra.is_empty());
        let k_dur = mp3_duration(audio.as_ref().unwrap());
        let s_dur = mp3_duration(singer.as_ref().unwrap());
        assert!((k_dur - 7.0).abs() < 0.25, "karaoke dur={}", k_dur);
        assert!((s_dur - 7.0).abs() < 0.25, "singer dur={}", s_dur);
    }

    #[tokio::test]
    async fn parse_batch_start_request_handles_json_and_multipart_files() {
        // 1. JSON body (backwards compatible)
        let json_req = Request::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"items":[{"title":"Song A","artist":"Artist A"}]}"#,
            ))
            .unwrap();
        let json_items = parse_batch_start_request(json_req)
            .await
            .unwrap_or_else(|e| panic!("unexpected json error: {} {}", e.0, e.1));
        assert_eq!(json_items.len(), 1);
        assert_eq!(json_items[0].title, "Song A");
        assert!(json_items[0].karaoke_file.is_none());

        // 2. Multipart body with items JSON + karaoke_file_0 + singer_file_1
        let boundary = "----SingAlongTestBoundary";
        let payload = format!(
            "--{b}\r\n\
             Content-Disposition: form-data; name=\"items\"\r\n\r\n\
             [{{\"title\":\"Song 1\",\"artist\":\"Artist 1\"}},{{\"title\":\"Song 2\",\"artist\":\"Artist 2\"}}]\r\n\
             --{b}\r\n\
             Content-Disposition: form-data; name=\"karaoke_file_0\"; filename=\"my_karaoke.wav\"\r\n\
             Content-Type: audio/wav\r\n\r\n\
             FAKEWAVBYTES\r\n\
             --{b}\r\n\
             Content-Disposition: form-data; name=\"singer_file_1\"; filename=\"original.mp3\"\r\n\
             Content-Type: audio/mpeg\r\n\r\n\
             FAKEMP3BYTES\r\n\
             --{b}--\r\n",
            b = boundary
        );
        let mp_req = Request::builder()
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={}", boundary),
            )
            .body(Body::from(payload))
            .unwrap();
        let mp_items = parse_batch_start_request(mp_req)
            .await
            .unwrap_or_else(|e| panic!("unexpected multipart error: {} {}", e.0, e.1));
        assert_eq!(mp_items.len(), 2);
        assert_eq!(
            mp_items[0].karaoke_file,
            Some((b"FAKEWAVBYTES".to_vec(), ".wav".to_string()))
        );
        assert!(mp_items[0].singer_file.is_none());
        assert!(mp_items[1].karaoke_file.is_none());
        assert_eq!(
            mp_items[1].singer_file,
            Some((b"FAKEMP3BYTES".to_vec(), ".mp3".to_string()))
        );
    }

    #[test]
    fn audio_and_video_mime_derive_from_extension() {
        assert_eq!(audio_mime_for(Path::new("audio.wav")), "audio/wav");
        assert_eq!(audio_mime_for(Path::new("AUDIO.WAV")), "audio/wav");
        assert_eq!(audio_mime_for(Path::new("audio.m4a")), "audio/mp4");
        assert_eq!(audio_mime_for(Path::new("audio.mp4")), "audio/mp4");
        assert_eq!(audio_mime_for(Path::new("audio.ogg")), "audio/ogg");
        assert_eq!(audio_mime_for(Path::new("audio.opus")), "audio/ogg");
        assert_eq!(audio_mime_for(Path::new("audio.flac")), "audio/flac");
        assert_eq!(audio_mime_for(Path::new("audio.webm")), "audio/webm");
        assert_eq!(audio_mime_for(Path::new("audio.aac")), "audio/aac");
        assert_eq!(audio_mime_for(Path::new("audio.mp3")), "audio/mpeg");
        assert_eq!(audio_mime_for(Path::new("audio.unknown")), "audio/mpeg");

        assert_eq!(video_mime_for(Path::new("video.mp4")), "video/mp4");
        assert_eq!(video_mime_for(Path::new("video.webm")), "video/webm");
        assert_eq!(video_mime_for(Path::new("video.MOV")), "video/quicktime");
        assert_eq!(video_mime_for(Path::new("video.mkv")), "video/x-matroska");
    }

    #[tokio::test]
    async fn file_response_streams_range_and_omits_attachment_for_playback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audio.wav");
        // Larger than the 256 KiB single-buffer threshold to exercise streaming + non-zero Range seek
        let payload: Vec<u8> = (0..(300 * 1024)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &payload).unwrap();

        // Playback route (filename = None): accurate MIME, no Content-Disposition
        let res = file_response(&path, audio_mime_for(&path), None, &HeaderMap::new())
            .await
            .unwrap_or_else(|e| panic!("unexpected error: {} {}", e.0, e.1));
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers().get(header::CONTENT_TYPE).unwrap(),
            "audio/wav"
        );
        assert!(res.headers().get(header::CONTENT_DISPOSITION).is_none());
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), payload.as_slice());

        // Range request starting mid-file and spanning multiple 256 KiB chunks
        let mut range_headers = HeaderMap::new();
        range_headers.insert(header::RANGE, HeaderValue::from_static("bytes=1024-290000"));
        let partial = file_response(&path, audio_mime_for(&path), None, &range_headers)
            .await
            .unwrap_or_else(|e| panic!("unexpected error: {} {}", e.0, e.1));
        assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            partial.headers().get(header::CONTENT_RANGE).unwrap(),
            &format!("bytes 1024-290000/{}", payload.len())
        );
        let slice = axum::body::to_bytes(partial.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(slice.as_ref(), &payload[1024..=290000]);

        // Download route (filename = Some): keeps Content-Disposition: attachment
        let dl = file_response(
            &path,
            "text/plain; charset=utf-8",
            Some("song.lrc"),
            &HeaderMap::new(),
        )
        .await
        .unwrap_or_else(|e| panic!("unexpected error: {} {}", e.0, e.1));
        assert_eq!(
            dl.headers().get(header::CONTENT_DISPOSITION).unwrap(),
            "attachment; filename=\"song.lrc\""
        );
    }
}
