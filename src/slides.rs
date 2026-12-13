//! Reusable custom slides (intro, about-me, picture/caption, audio, video) and performance item resolution.
//!
//! Stored on disk under `DATA_DIR/slides/<id>/`: `slide.json` plus optional `image.<ext>`, `audio.<ext>`, `video.mp4`,
//! and cached video poster `thumbnail.png`.
//! Performance JSON files store an ordered `items[]` array mixing songs (with optional hida overrides) and custom
//! slides (with optional `link_next` grouping), while keeping `song_ids[]` in sync for backward compatibility.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::audio;
use crate::background::{self, HEIGHT, WIDTH};
use crate::config::{ensure_dirs, paths};
use crate::py::{self, Dict};
use crate::song::{Hida, Song};
use crate::storage;

/// Default durations (seconds) used in MP4 exports when not specified in the export request.
pub const DEFAULT_HIDA_QUESTION_SEC: f64 = 10.0;
pub const DEFAULT_HIDA_ANSWER_SEC: f64 = 6.0;
pub const DEFAULT_CUSTOM_SLIDE_SEC: f64 = 5.0;

#[derive(Clone, Copy, Debug)]
pub struct VideoSlideDurations {
    pub hida_question_sec: f64,
    pub hida_answer_sec: f64,
    pub custom_slide_sec: f64,
}

impl Default for VideoSlideDurations {
    fn default() -> Self {
        Self {
            hida_question_sec: DEFAULT_HIDA_QUESTION_SEC,
            hida_answer_sec: DEFAULT_HIDA_ANSWER_SEC,
            custom_slide_sec: DEFAULT_CUSTOM_SLIDE_SEC,
        }
    }
}

/// One reusable custom slide in the library (`DATA_DIR/slides/<id>/slide.json`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CustomSlide {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default)]
    pub title: String,
    /// "image" (picture + optional text + optional audio), "text" (text card), or "video" (MP4 video)
    #[serde(default = "default_kind")]
    pub kind: String,
    /// Optional heading/caption text. When empty on an image slide, the image fills the entire slide.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// End behavior for audio-on-image or video slides in PPTX & Live Stage: "loop" or "advance"
    #[serde(default)]
    pub media_end: String,
    /// Automatically inserted at the start of every new performance
    #[serde(default)]
    pub auto_include: bool,
    /// When auto_include is true, keeps this slide pinned at the end of the opening slides
    #[serde(default)]
    pub auto_pin_end: bool,
    /// Ordering among auto-included slides within its pin group (smaller appears first)
    #[serde(default)]
    pub auto_order: i64,
    /// Optional MP4 duration override (seconds); when None, uses audio/video duration or the export default
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mp4_duration: Option<f64>,
    /// Probed duration of the attached audio or video (seconds)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    #[serde(default)]
    pub has_image: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_filename: Option<String>,
    #[serde(default)]
    pub has_audio: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_filename: Option<String>,
    #[serde(default)]
    pub has_video: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_kind() -> String {
    "image".into()
}

pub fn default_media_end_for_kind(kind: &str) -> &'static str {
    if kind == "video" {
        "advance"
    } else {
        "loop"
    }
}

/// Timestamp (in seconds) sampled for a video custom slide's poster/thumbnail frame (midpoint of the clip).
pub fn video_thumbnail_timestamp(duration: f64) -> f64 {
    duration.max(0.0) * 0.5
}

impl CustomSlide {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    pub fn loops_media(&self) -> bool {
        match self.media_end.as_str() {
            "loop" => true,
            "advance" => false,
            _ => self.kind != "video",
        }
    }

    pub fn image_file(&self) -> Option<PathBuf> {
        let name = self.image_filename.as_deref()?;
        let p = paths().slides.join(&self.id).join(name);
        p.exists().then_some(p)
    }

    pub fn audio_file(&self) -> Option<PathBuf> {
        let name = self.audio_filename.as_deref()?;
        let p = paths().slides.join(&self.id).join(name);
        p.exists().then_some(p)
    }

    pub fn video_file(&self) -> Option<PathBuf> {
        let name = self.video_filename.as_deref()?;
        let p = paths().slides.join(&self.id).join(name);
        p.exists().then_some(p)
    }

    pub fn thumbnail_file(&self) -> Option<PathBuf> {
        let p = paths().slides.join(&self.id).join("thumbnail.png");
        p.exists().then_some(p)
    }
}

/// One resolved item in a performance export pipeline (PPTX or MP4).
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum ResolvedItem {
    Song { song: Song, hida: Option<Hida> },
    CustomSlide(CustomSlide),
}

/// Resolve a performance dict (`items[]` or legacy `song_ids[]`) into exportable items with hidot resolved.
pub fn resolve_performance_items(perf: &Dict) -> Vec<ResolvedItem> {
    let hida_level = perf
        .get("hida_level")
        .and_then(Value::as_str)
        .unwrap_or("none");
    let mut out = Vec::new();
    if let Some(Value::Array(items)) = perf.get("items") {
        for item in items {
            match item.get("type").and_then(Value::as_str) {
                Some("slide") => {
                    if let Some(id) = item.get("slide_id").and_then(Value::as_str) {
                        if let Some(slide) = get_slide(id) {
                            out.push(ResolvedItem::CustomSlide(slide));
                        }
                    }
                }
                Some("song") => {
                    if let Some(id) = item.get("song_id").and_then(Value::as_str) {
                        if let Some(song) = storage::get_song(id) {
                            let mode = item.get("hida_mode").and_then(Value::as_str);
                            let hida_id = item.get("hida_id").and_then(Value::as_str);
                            let hida = song.resolve_hida(hida_level, mode, hida_id).cloned();
                            out.push(ResolvedItem::Song { song, hida });
                        }
                    }
                }
                _ => {}
            }
        }
        return out;
    }
    // Legacy performance with only song_ids
    if let Some(Value::Array(ids)) = perf.get("song_ids") {
        for id in ids {
            if let Some(id) = id.as_str() {
                if let Some(song) = storage::get_song(id) {
                    let hida = song.resolve_hida(hida_level, None, None).cloned();
                    out.push(ResolvedItem::Song { song, hida });
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------- filesystem CRUD

fn prefix_files(folder: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .to_lowercase()
                .starts_with(prefix)
        })
        .map(|e| e.path())
        .collect()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!(".{}.{}.{}.tmp", file_name(path), std::process::id(), seq);
    let temp = path.with_file_name(name);
    if let Err(e) = std::fs::write(&temp, bytes) {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    Ok(())
}

fn hydrate_slide(folder: &Path, mut slide: CustomSlide) -> CustomSlide {
    let id = file_name(folder);
    if slide.id.is_empty() {
        slide.id = id;
    }
    if !matches!(slide.media_end.as_str(), "loop" | "advance") {
        slide.media_end = default_media_end_for_kind(&slide.kind).into();
    }
    let img = prefix_files(folder, "image.").into_iter().next();
    slide.has_image = img.is_some();
    slide.image_filename = img.map(|p| file_name(&p));
    let aud = prefix_files(folder, "audio.").into_iter().next();
    slide.has_audio = aud.is_some();
    slide.audio_filename = aud.map(|p| file_name(&p));
    let vid = prefix_files(folder, "video.").into_iter().next();
    slide.has_video = vid.is_some();
    slide.video_filename = vid.map(|p| file_name(&p));
    slide
}

pub fn get_slide(id: &str) -> Option<CustomSlide> {
    ensure_dirs();
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return None;
    }
    let folder = paths().slides.join(id);
    let json_path = folder.join("slide.json");
    let text = std::fs::read_to_string(&json_path).ok()?;
    let slide: CustomSlide = serde_json::from_str(&text).ok()?;
    Some(hydrate_slide(&folder, slide))
}

/// Sort custom slides: auto-included unpinned (by auto_order), then auto-included pinned at end
/// (by auto_order), then non-auto slides alphabetically by title.
pub fn sort_slides(slides: &mut [CustomSlide]) {
    slides.sort_by(|a, b| {
        b.auto_include
            .cmp(&a.auto_include)
            .then_with(|| {
                if a.auto_include && b.auto_include {
                    a.auto_pin_end
                        .cmp(&b.auto_pin_end)
                        .then_with(|| a.auto_order.cmp(&b.auto_order))
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| py::lower(&a.title).cmp(&py::lower(&b.title)))
    });
}

fn resolve_saved_auto_fields(
    slide: &mut CustomSlide,
    existing: Option<&CustomSlide>,
    all_slides: &[CustomSlide],
) {
    if !slide.auto_include {
        slide.auto_pin_end = false;
        slide.auto_order = 0;
        return;
    }
    if let Some(prev) = existing {
        if prev.auto_include && prev.auto_pin_end == slide.auto_pin_end && prev.auto_order > 0 {
            slide.auto_order = prev.auto_order;
            return;
        }
    }
    let max_order = all_slides
        .iter()
        .filter(|s| s.id != slide.id && s.auto_include && s.auto_pin_end == slide.auto_pin_end)
        .map(|s| s.auto_order)
        .max()
        .unwrap_or(0);
    slide.auto_order = max_order.max(0) + 1;
}

pub fn list_slides() -> Vec<CustomSlide> {
    ensure_dirs();
    let Ok(entries) = std::fs::read_dir(&paths().slides) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let folder = entry.path();
        if !folder.is_dir() {
            continue;
        }
        let json_path = folder.join("slide.json");
        let Ok(text) = std::fs::read_to_string(&json_path) else {
            continue;
        };
        if let Ok(slide) = serde_json::from_str::<CustomSlide>(&text) {
            out.push(hydrate_slide(&folder, slide));
        }
    }
    sort_slides(&mut out);
    out
}

fn unused_slide_id(title: &str) -> String {
    let base = storage::slugify(title);
    let base = if base.is_empty() {
        format!("slide-{}", py::time_now() as i64)
    } else {
        base
    };
    let taken = |id: &str| paths().slides.join(id).join("slide.json").exists();
    if !taken(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{}-{}", base, n))
        .find(|id| !taken(id))
        .unwrap()
}

pub struct SlideMediaUpload {
    pub image: Option<(Vec<u8>, String)>,
    pub audio: Option<(Vec<u8>, String)>,
    pub video: Option<(Vec<u8>, String)>,
    pub remove_image: bool,
    pub remove_audio: bool,
    pub remove_video: bool,
}

pub fn save_slide(mut slide: CustomSlide, upload: SlideMediaUpload) -> Result<CustomSlide, String> {
    ensure_dirs();
    slide.title = slide.title.trim().to_string();
    if slide.title.is_empty() {
        return Err("נא להזין שם לשקופית".into());
    }
    if !matches!(slide.kind.as_str(), "image" | "text" | "video") {
        slide.kind = "image".into();
    }
    if !matches!(slide.media_end.as_str(), "loop" | "advance") {
        slide.media_end = default_media_end_for_kind(&slide.kind).into();
    }
    let existing = if slide.id.is_empty() {
        slide.id = unused_slide_id(&slide.title);
        None
    } else if slide.id.contains('/') || slide.id.contains('\\') || slide.id.contains("..") {
        return Err("מזהה שקופית לא תקין".into());
    } else {
        get_slide(&slide.id)
    };
    let all_slides = list_slides();
    resolve_saved_auto_fields(&mut slide, existing.as_ref(), &all_slides);

    // Validate image bytes before creating/modifying files
    if let Some((ref bytes, _)) = upload.image {
        background::image_dimensions(bytes)
            .map_err(|e| format!("קובץ התמונה אינו תקין (נדרש PNG או JPEG): {}", e))?;
    }

    let folder = paths().slides.join(&slide.id);
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;

    // Validate video bytes with h264::probe before storing
    let mut probed_video_dur: Option<f64> = None;
    if let Some((ref bytes, _)) = upload.video {
        let tmp = folder.join(format!(".probe-{}.mp4", std::process::id()));
        std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        let probe_res = crate::h264::probe(&tmp);
        let _ = std::fs::remove_file(&tmp);
        let info = probe_res?;
        probed_video_dur = Some(py::round_to(info.duration, 1));
    }

    if upload.remove_image || slide.kind == "video" {
        for old in prefix_files(&folder, "image.") {
            let _ = std::fs::remove_file(old);
        }
    }
    if let Some((bytes, ext)) = upload.image {
        let ext = normalize_img_ext(&ext, &bytes);
        let target = folder.join(format!("image{}", ext));
        write_atomic(&target, &bytes).map_err(|e| e.to_string())?;
        for old in prefix_files(&folder, "image.") {
            if old != target {
                let _ = std::fs::remove_file(old);
            }
        }
    }

    if upload.remove_audio || slide.kind == "video" {
        for old in prefix_files(&folder, "audio.") {
            let _ = std::fs::remove_file(old);
        }
    }
    if let Some((bytes, ext)) = upload.audio {
        let ext = if ext.is_empty() {
            ".mp3".to_string()
        } else {
            ext.to_lowercase()
        };
        let target = folder.join(format!("audio{}", ext));
        write_atomic(&target, &bytes).map_err(|e| e.to_string())?;
        for old in prefix_files(&folder, "audio.") {
            if old != target {
                let _ = std::fs::remove_file(old);
            }
        }
    }

    if upload.remove_video || slide.kind != "video" {
        for old in prefix_files(&folder, "video.") {
            let _ = std::fs::remove_file(old);
        }
        let _ = std::fs::remove_file(folder.join("thumbnail.png"));
    }
    if let Some((bytes, _)) = upload.video {
        let _ = std::fs::remove_file(folder.join("thumbnail.png"));
        let target = folder.join("video.mp4");
        write_atomic(&target, &bytes).map_err(|e| e.to_string())?;
        for old in prefix_files(&folder, "video.") {
            if old != target {
                let _ = std::fs::remove_file(old);
            }
        }
    }

    // Recompute media flags and probed duration
    let mut slide = hydrate_slide(&folder, slide);
    slide.duration = if slide.kind == "video" {
        if let Some(d) = probed_video_dur {
            Some(d)
        } else if let Some(vp) = slide.video_file() {
            crate::h264::probe(&vp)
                .ok()
                .map(|i| py::round_to(i.duration, 1))
        } else {
            None
        }
    } else if let Some(ap) = slide.audio_file() {
        let d = audio::probe_duration(&ap);
        (d > 0.0).then(|| py::round_to(d, 1))
    } else {
        None
    };

    if slide.kind == "video" && slide.has_video && !folder.join("thumbnail.png").exists() {
        let _ = ensure_video_thumbnail(&slide);
    }

    slide.updated_at = Some(py::time_now());
    let json = py::json_pretty(&slide.to_value());
    write_atomic(&folder.join("slide.json"), json.as_bytes()).map_err(|e| e.to_string())?;
    Ok(slide)
}

/// Return the cached `thumbnail.png` for a video slide, generating it from `video.mp4` on demand if missing.
pub fn ensure_video_thumbnail(slide: &CustomSlide) -> Result<PathBuf, String> {
    let folder = paths().slides.join(&slide.id);
    ensure_video_thumbnail_in(&folder, slide)
}

fn ensure_video_thumbnail_in(folder: &Path, slide: &CustomSlide) -> Result<PathBuf, String> {
    if slide.kind != "video" {
        return Err("Slide is not a video".into());
    }
    let thumb_path = folder.join("thumbnail.png");
    if thumb_path.exists() {
        return Ok(thumb_path);
    }
    let video_name = slide
        .video_filename
        .as_deref()
        .ok_or("Slide video not found")?;
    let video_path = folder.join(video_name);
    if !video_path.exists() {
        return Err("Slide video not found".into());
    }
    let duration = match slide.duration {
        Some(d) if d > 0.0 => d,
        _ => crate::h264::probe(&video_path)
            .map(|i| i.duration)
            .unwrap_or(0.0),
    };
    let png = crate::h264::poster_png(&video_path, video_thumbnail_timestamp(duration))?;
    write_atomic(&thumb_path, &png).map_err(|e| e.to_string())?;
    Ok(thumb_path)
}

fn normalize_img_ext(ext: &str, bytes: &[u8]) -> String {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        ".png".into()
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        ".jpg".into()
    } else if !ext.is_empty() {
        ext.to_lowercase()
    } else {
        ".png".into()
    }
}

pub fn delete_slide(id: &str) -> bool {
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return false;
    }
    let folder = paths().slides.join(id);
    folder.is_dir() && std::fs::remove_dir_all(&folder).is_ok()
}

/// Apply an explicit auto-include ordering plan across `slides` in place, returning the IDs
/// of slides whose `(auto_include, auto_pin_end, auto_order)` changed.
fn apply_auto_order_plan(
    slides: &mut [CustomSlide],
    unpinned_ids: &[String],
    pinned_ids: &[String],
) -> Vec<String> {
    use std::collections::{HashMap, HashSet};

    let known: HashSet<&str> = slides.iter().map(|s| s.id.as_str()).collect();
    let mut plan: HashMap<&str, (bool, i64)> = HashMap::new();

    let mut next_unpinned: i64 = 1;
    for id in unpinned_ids {
        let id_str = id.as_str();
        if known.contains(id_str) && !plan.contains_key(id_str) {
            plan.insert(id_str, (false, next_unpinned));
            next_unpinned += 1;
        }
    }

    let mut next_pinned: i64 = 1;
    for id in pinned_ids {
        let id_str = id.as_str();
        if known.contains(id_str) && !plan.contains_key(id_str) {
            plan.insert(id_str, (true, next_pinned));
            next_pinned += 1;
        }
    }

    let mut changed_ids = Vec::new();
    for slide in slides.iter_mut() {
        let desired = match plan.get(slide.id.as_str()) {
            Some(&(pin_end, order)) => (true, pin_end, order),
            None => (false, false, 0),
        };
        let current = (slide.auto_include, slide.auto_pin_end, slide.auto_order);
        if current != desired {
            slide.auto_include = desired.0;
            slide.auto_pin_end = desired.1;
            slide.auto_order = desired.2;
            changed_ids.push(slide.id.clone());
        }
    }

    sort_slides(slides);
    changed_ids
}

/// Persist the auto-include membership, pin-at-end state, and normalized order across all slides.
/// Only rewrites `slide.json` for slides whose auto-include fields actually changed.
pub fn update_auto_order(
    unpinned_ids: &[String],
    pinned_ids: &[String],
) -> Result<Vec<CustomSlide>, String> {
    ensure_dirs();
    let mut slides = list_slides();
    let changed: std::collections::HashSet<String> =
        apply_auto_order_plan(&mut slides, unpinned_ids, pinned_ids)
            .into_iter()
            .collect();

    for slide in &slides {
        if !changed.contains(&slide.id) {
            continue;
        }
        let folder = paths().slides.join(&slide.id);
        if !folder.is_dir() {
            continue;
        }
        let json = py::json_pretty(&slide.to_value());
        write_atomic(&folder.join("slide.json"), json.as_bytes()).map_err(|e| e.to_string())?;
    }

    Ok(slides)
}

// ---------------------------------------------------------------- shared visual styling for hidot & cards

/// Light-blue vertical gradient background matching the reference hida & prompt slides (1920x1080 RGB).
/// Top: #F4F7FC (near-white ice blue) -> 75%: #D3E1F2 -> Bottom: #C0D3EC.
pub fn card_gradient_rgb() -> Vec<u8> {
    let mut rgb = vec![0u8; WIDTH * HEIGHT * 3];
    for y in 0..HEIGHT {
        let t = y as f32 / (HEIGHT - 1) as f32;
        let (r, g, b) = if t < 0.75 {
            let u = t / 0.75;
            (
                lerp(244.0, 211.0, u),
                lerp(247.0, 225.0, u),
                lerp(252.0, 242.0, u),
            )
        } else {
            let u = (t - 0.75) / 0.25;
            (
                lerp(211.0, 192.0, u),
                lerp(225.0, 211.0, u),
                lerp(242.0, 236.0, u),
            )
        };
        let row = y * WIDTH * 3;
        for x in 0..WIDTH {
            let off = row + x * 3;
            rgb[off] = r;
            rgb[off + 1] = g;
            rgb[off + 2] = b;
        }
    }
    rgb
}

fn lerp(a: f32, b: f32, t: f32) -> u8 {
    (a + (b - a) * t).round().clamp(0.0, 255.0) as u8
}

/// Strip an already-typed Hebrew/English prefix ("חידה:", "החידה:", "תשובה:", "התשובה:") so we can render
/// one clean bold label without duplicating it.
pub fn hida_label_and_body(text: &str, is_answer: bool) -> (&'static str, String) {
    let trimmed = text.trim();
    let (label, prefixes): (&'static str, &[&str]) = if is_answer {
        ("תשובה:", &["תשובה:", "התשובה:", "תשובה :", "התשובה :"])
    } else {
        ("חידה:", &["חידה:", "החידה:", "חידה :", "החידה :"])
    };
    for p in prefixes {
        if let Some(rest) = trimmed.strip_prefix(p) {
            return (label, rest.trim_start().to_string());
        }
    }
    (label, trimmed.to_string())
}

/// Geometry (in 1920x1080 pixels: x, y, w, h) for a hida or captioned custom slide.
#[derive(Clone, Copy, Debug)]
pub struct RectPx {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Decide text & image boxes for a hida or captioned slide (1920x1080 canvas).
/// - Portrait/square image with body text: side-by-side (image on left for RTL, right for LTR; matching hida2/hida3/hida4/hida5).
/// - Wide landscape image or short title-style caption (like Slide 119): text on top, image centered below.
pub fn card_layout(
    has_text: bool,
    img_dims: Option<(usize, usize)>,
    is_rtl: bool,
    short_caption: bool,
) -> (Option<RectPx>, Option<RectPx>) {
    let w = WIDTH as f64;
    let h = HEIGHT as f64;
    match (has_text, img_dims) {
        (false, None) => (None, None),
        (false, Some((iw, ih))) => {
            // Full-screen contain (exact 16:9 fills edge-to-edge)
            let rect = fit_contain(
                iw,
                ih,
                RectPx {
                    x: 0.0,
                    y: 0.0,
                    w,
                    h,
                },
            );
            (None, Some(rect))
        }
        (true, None) => (
            Some(RectPx {
                x: 140.0,
                y: 120.0,
                w: w - 280.0,
                h: h - 240.0,
            }),
            None,
        ),
        (true, Some((iw, ih))) => {
            let aspect = iw as f64 / ih.max(1) as f64;
            let stacked = short_caption || aspect >= 1.35;
            if stacked {
                let text_h = if short_caption { 210.0 } else { 420.0 };
                let text_box = RectPx {
                    x: 110.0,
                    y: 65.0,
                    w: w - 220.0,
                    h: text_h,
                };
                let img_area = RectPx {
                    x: 160.0,
                    y: text_box.y + text_box.h + 36.0,
                    w: w - 320.0,
                    h: h - (text_box.y + text_box.h + 36.0) - 64.0,
                };
                (Some(text_box), Some(fit_contain(iw, ih, img_area)))
            } else {
                // Side-by-side: for RTL text on right, image on left (matching hida2/hida3/hida4/hida5!)
                let pad_x = 85.0;
                let gap = 64.0;
                let img_w = 690.0;
                let text_w = w - 2.0 * pad_x - gap - img_w;
                let (img_x, text_x) = if is_rtl {
                    (pad_x, pad_x + img_w + gap)
                } else {
                    (pad_x + text_w + gap, pad_x)
                };
                let text_box = RectPx {
                    x: text_x,
                    y: 95.0,
                    w: text_w,
                    h: h - 190.0,
                };
                let img_area = RectPx {
                    x: img_x,
                    y: 95.0,
                    w: img_w,
                    h: h - 190.0,
                };
                (Some(text_box), Some(fit_contain(iw, ih, img_area)))
            }
        }
    }
}

pub fn fit_contain(iw: usize, ih: usize, area: RectPx) -> RectPx {
    let scale = (area.w / iw.max(1) as f64).min(area.h / ih.max(1) as f64);
    let rw = iw as f64 * scale;
    let rh = ih as f64 * scale;
    RectPx {
        x: area.x + (area.w - rw) / 2.0,
        y: area.y + (area.h - rh) / 2.0,
        w: rw,
        h: rh,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hida_resolution_handles_symmetric_fallback_and_overrides() {
        let h_easy = Hida {
            id: "e1".into(),
            difficulty: Some("easy".into()),
            question: Some("Q easy".into()),
            answer: Some("A easy".into()),
            ..Default::default()
        };
        let h_hard = Hida {
            id: "h1".into(),
            difficulty: Some("hard".into()),
            question: Some("Q hard".into()),
            answer: Some("A hard".into()),
            ..Default::default()
        };

        let only_hard = Song {
            hidot: vec![h_hard.clone()],
            ..Default::default()
        };
        assert_eq!(
            only_hard
                .resolve_hida("easy", None, None)
                .map(|h| h.id.as_str()),
            Some("h1")
        );
        assert_eq!(only_hard.resolve_hida("none", None, None), None);
        assert_eq!(only_hard.resolve_hida("easy", Some("none"), None), None);

        let only_easy = Song {
            hidot: vec![h_easy.clone()],
            ..Default::default()
        };
        assert_eq!(
            only_easy
                .resolve_hida("hard", None, None)
                .map(|h| h.id.as_str()),
            Some("e1")
        );

        let both = Song {
            hidot: vec![h_easy.clone(), h_hard.clone()],
            ..Default::default()
        };
        assert_eq!(
            both.resolve_hida("easy", None, None).map(|h| h.id.as_str()),
            Some("e1")
        );
        assert_eq!(
            both.resolve_hida("hard", None, None).map(|h| h.id.as_str()),
            Some("h1")
        );
        assert_eq!(
            both.resolve_hida("easy", Some("specific"), Some("h1"))
                .map(|h| h.id.as_str()),
            Some("h1")
        );
        assert_eq!(
            both.resolve_hida("none", Some("specific"), Some("e1"))
                .map(|h| h.id.as_str()),
            Some("e1")
        );
    }

    #[test]
    fn label_stripping_avoids_duplicate_prefix() {
        assert_eq!(
            hida_label_and_body("חידה: מי כתב?", false),
            ("חידה:", "מי כתב?".into())
        );
        assert_eq!(
            hida_label_and_body("החידה: כולנו מכירים", false),
            ("חידה:", "כולנו מכירים".into())
        );
        assert_eq!(
            hida_label_and_body("מי כתב?", false),
            ("חידה:", "מי כתב?".into())
        );
        assert_eq!(
            hida_label_and_body("תשובה: נעמי שמר", true),
            ("תשובה:", "נעמי שמר".into())
        );
    }

    #[test]
    fn answer_image_reuses_question_image_by_default() {
        let mut h = Hida {
            question_image: Some("hida-1-q.png".into()),
            ..Default::default()
        };
        assert_eq!(h.effective_answer_image(), Some("hida-1-q.png"));
        h.answer_image = Some("hida-1-a.png".into());
        assert_eq!(h.effective_answer_image(), Some("hida-1-a.png"));
        h.answer_image_mode = Some("none".into());
        assert_eq!(h.effective_answer_image(), None);
    }

    #[test]
    fn card_gradient_has_full_hd_rgb_size() {
        let rgb = card_gradient_rgb();
        assert_eq!(rgb.len(), WIDTH * HEIGHT * 3);
        // Top is lighter than bottom
        assert!(rgb[0] > rgb[(HEIGHT - 1) * WIDTH * 3]);
    }

    #[test]
    fn song_with_hidot_roundtrips_json() {
        let val = json!({
            "id": "s1",
            "title": "Test",
            "verses": [],
            "hidot": [{
                "id": "q1",
                "difficulty": "hard",
                "question": "Who?",
                "answer": "Me",
                "question_image": "hida-q1-q.png"
            }]
        });
        let song = Song::from_value(val);
        assert_eq!(song.hidot.len(), 1);
        assert_eq!(song.hidot[0].difficulty_str(), "hard");
        assert_eq!(
            song.hidot[0].effective_answer_image(),
            Some("hida-q1-q.png")
        );
    }

    #[test]
    fn media_end_defaults_to_advance_for_video_and_loop_for_others() {
        assert_eq!(default_media_end_for_kind("video"), "advance");
        assert_eq!(default_media_end_for_kind("image"), "loop");
        assert_eq!(default_media_end_for_kind("text"), "loop");

        let video_default: CustomSlide =
            serde_json::from_value(json!({ "title": "Intro", "kind": "video" })).unwrap();
        assert!(!video_default.loops_media());

        let video_loop: CustomSlide = serde_json::from_value(
            json!({ "title": "Intro", "kind": "video", "media_end": "loop" }),
        )
        .unwrap();
        assert!(video_loop.loops_media());

        let image_default: CustomSlide =
            serde_json::from_value(json!({ "title": "Welcome", "kind": "image" })).unwrap();
        assert!(image_default.loops_media());
    }

    #[test]
    fn video_thumbnail_timestamp_picks_midpoint() {
        assert_eq!(video_thumbnail_timestamp(0.0), 0.0);
        assert_eq!(video_thumbnail_timestamp(-5.0), 0.0);
        assert_eq!(video_thumbnail_timestamp(10.0), 5.0);
        assert_eq!(video_thumbnail_timestamp(120.0), 60.0);
    }

    #[test]
    fn ensure_video_thumbnail_generates_and_caches_png() {
        use crate::mp4;
        use crate::video::{VideoEncoder, OUTPUT_H, OUTPUT_W};

        let dir = tempfile::tempdir().unwrap();
        let video_path = dir.path().join("video.mp4");

        let mut encoder = VideoEncoder::new(3, false).unwrap();
        let mut samples = Vec::new();
        for n in 0..3usize {
            let mut yuv = vec![128u8; OUTPUT_W * OUTPUT_H * 3 / 2];
            yuv[..OUTPUT_W * OUTPUT_H].fill(50 + (n as u8) * 50);
            let (data, sync) = encoder.encode(&yuv).unwrap();
            samples.push(mp4::OutSample {
                data,
                duration: 100,
                cts: 0,
                sync,
            });
        }
        let track = mp4::OutTrack {
            handler: *b"vide",
            timescale: 1000,
            sample_entry: mp4::avc1_entry(
                OUTPUT_W as u16,
                OUTPUT_H as u16,
                &encoder.sps,
                &encoder.pps,
            ),
            width: OUTPUT_W as u32,
            height: OUTPUT_H as u32,
            edits: Vec::new(),
            samples,
        };
        mp4::write_movie(&video_path, &[track]).unwrap();

        let slide = CustomSlide {
            id: "vid-1".into(),
            title: "Clip".into(),
            kind: "video".into(),
            has_video: true,
            video_filename: Some("video.mp4".into()),
            duration: Some(0.3),
            ..Default::default()
        };

        // First call generates thumbnail.png
        let thumb_path = ensure_video_thumbnail_in(dir.path(), &slide).unwrap();
        assert_eq!(thumb_path, dir.path().join("thumbnail.png"));
        let png = std::fs::read(&thumb_path).unwrap();
        assert_eq!(background::image_dimensions(&png).unwrap(), (960, 540));

        // Second call returns cached thumbnail without needing video.mp4
        std::fs::remove_file(&video_path).unwrap();
        let cached = ensure_video_thumbnail_in(dir.path(), &slide).unwrap();
        assert_eq!(cached, thumb_path);

        // Non-video slides are rejected
        let img_slide = CustomSlide {
            kind: "image".into(),
            ..slide
        };
        assert!(ensure_video_thumbnail_in(dir.path(), &img_slide).is_err());
    }

    fn make_slide(
        id: &str,
        title: &str,
        auto_include: bool,
        auto_pin_end: bool,
        auto_order: i64,
    ) -> CustomSlide {
        CustomSlide {
            id: id.into(),
            title: title.into(),
            kind: "image".into(),
            media_end: "loop".into(),
            auto_include,
            auto_pin_end,
            auto_order,
            ..Default::default()
        }
    }

    #[test]
    fn sort_slides_places_unpinned_then_pinned_then_other_alphabetically() {
        let mut list = vec![
            make_slide("o2", "Zebra", false, false, 0),
            make_slide("p2", "End 2", true, true, 2),
            make_slide("u2", "Intro 2", true, false, 2),
            make_slide("o1", "Alpha", false, true, 99),
            make_slide("p1", "End 1", true, true, 1),
            make_slide("u1", "Intro 1", true, false, 1),
        ];
        sort_slides(&mut list);
        let ids: Vec<&str> = list.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["u1", "u2", "p1", "p2", "o1", "o2"]);
    }

    #[test]
    fn resolve_saved_auto_fields_preserves_order_and_appends_to_matching_group() {
        let all = vec![
            make_slide("u1", "Intro 1", true, false, 1),
            make_slide("u2", "Intro 2", true, false, 2),
            make_slide("p1", "Outro 1", true, true, 1),
            make_slide("o1", "Solo", false, false, 0),
        ];

        // Editing an existing unpinned slide preserves its position
        let mut edited = make_slide("u1", "Intro 1 edited", true, false, 0);
        resolve_saved_auto_fields(&mut edited, Some(&all[0]), &all);
        assert_eq!(
            (edited.auto_include, edited.auto_pin_end, edited.auto_order),
            (true, false, 1)
        );

        // Enabling auto_include on a new slide appends after u2 (before pinned p1)
        let mut fresh = make_slide("u3", "New Intro", true, false, 0);
        resolve_saved_auto_fields(&mut fresh, None, &all);
        assert_eq!(
            (fresh.auto_include, fresh.auto_pin_end, fresh.auto_order),
            (true, false, 3)
        );

        // Moving an unpinned slide to pinned appends to pinned group
        let mut pinned = make_slide("u1", "Intro 1", true, true, 0);
        resolve_saved_auto_fields(&mut pinned, Some(&all[0]), &all);
        assert_eq!(
            (pinned.auto_include, pinned.auto_pin_end, pinned.auto_order),
            (true, true, 2)
        );

        // Disabling auto_include clears pin and order
        let mut disabled = make_slide("p1", "Outro 1", false, true, 5);
        resolve_saved_auto_fields(&mut disabled, Some(&all[2]), &all);
        assert_eq!(
            (
                disabled.auto_include,
                disabled.auto_pin_end,
                disabled.auto_order
            ),
            (false, false, 0)
        );
    }

    #[test]
    fn apply_auto_order_plan_normalizes_groups_and_reports_only_changed_slides() {
        let mut slides = vec![
            make_slide("u1", "Welcome", true, false, 1),
            make_slide("u2", "Rules", true, false, 2),
            make_slide("p1", "Let's Go", true, true, 1),
            make_slide("o1", "Bonus", false, false, 0),
        ];

        // No-op plan reports zero changes
        let changed =
            apply_auto_order_plan(&mut slides, &["u1".into(), "u2".into()], &["p1".into()]);
        assert!(changed.is_empty());

        // Promote o1 to top of unpinned, move u2 to pinned, demote u1 to other, ignore unknown/duplicate IDs
        let changed = apply_auto_order_plan(
            &mut slides,
            &["o1".into(), "missing".into(), "o1".into()],
            &["p1".into(), "u2".into(), "o1".into()],
        );
        let ids: Vec<&str> = slides.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["o1", "p1", "u2", "u1"]);
        // p1 stayed (true, true, 1) so it should NOT be in changed
        assert!(!changed.contains(&"p1".to_string()));
        assert!(changed.contains(&"o1".to_string()));
        assert!(changed.contains(&"u2".to_string()));
        assert!(changed.contains(&"u1".to_string()));

        assert_eq!(
            (
                slides[0].auto_include,
                slides[0].auto_pin_end,
                slides[0].auto_order
            ),
            (true, false, 1)
        );
        assert_eq!(
            (
                slides[1].auto_include,
                slides[1].auto_pin_end,
                slides[1].auto_order
            ),
            (true, true, 1)
        );
        assert_eq!(
            (
                slides[2].auto_include,
                slides[2].auto_pin_end,
                slides[2].auto_order
            ),
            (true, true, 2)
        );
        assert_eq!(
            (
                slides[3].auto_include,
                slides[3].auto_pin_end,
                slides[3].auto_order
            ),
            (false, false, 0)
        );
    }
}
