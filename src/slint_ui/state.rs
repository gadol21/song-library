//! Application state structs, pure formatting/backdrop helpers, and UI sync functions.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use slint::{Color, Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, VecModel};

use super::audio_player::{AudioPlayer, MicCapture, DEFAULT_MIC_LABEL};
use super::importers::CsvProgress;
use super::verses::{
    active_verse_index, first_untimed_index, flat_words, split_karaoke_lines, verse_has_words,
    AudioCut, ReviewWordEntry,
};
use super::video_player::VideoPlayer;
use super::{
    AppWindow, AvailableSongItem, KaraokeLineItem, KaraokeWordItem, PerfListItem, PerfSongItem,
    SongItem, TranscriptReviewItem, VerseItem, WordChipItem,
};
use crate::song::{Song, Verse};
use crate::theme::{hex_to_rgb, highlight_color, is_hex_color, Theme as SongTheme};
use crate::{background, py, storage, video};

// ---------------------------------------------------------------------------
// Formatting & image helpers
// ---------------------------------------------------------------------------

pub fn format_mm_ss(seconds: f64) -> String {
    let s = seconds.max(0.0);
    let mins = (s / 60.0).floor() as u64;
    let rem = (s % 60.0).floor() as u64;
    format!("{:02}:{:02}", mins, rem)
}

pub fn format_mm_ss_tenths(seconds: f64) -> String {
    let s = seconds.max(0.0);
    let mins = (s / 60.0).floor() as u64;
    let rem = s - (mins as f64) * 60.0;
    format!("{:02}:{:04.1}", mins, rem)
}

pub fn format_minutes_he(seconds: f64) -> String {
    let mins = (seconds / 60.0).round() as u64;
    format!("{} דק'", mins)
}

pub fn parse_slint_color(hex: &str, fallback: Color) -> Color {
    if is_hex_color(hex) {
        let (r, g, b) = hex_to_rgb(hex);
        Color::from_rgb_u8(r, g, b)
    } else {
        fallback
    }
}

pub fn rgb_to_hex(r: u8, g: u8, b: u8) -> String {
    format!("#{:02X}{:02X}{:02X}", r, g, b)
}

const BACKDROP_CACHE_CAP: usize = 8;

type BackdropCacheKey = (String, usize, usize);
type BackdropCacheEntry = (BackdropCacheKey, Arc<Vec<u8>>);

fn backdrop_cache() -> &'static Mutex<VecDeque<BackdropCacheEntry>> {
    static CACHE: OnceLock<Mutex<VecDeque<BackdropCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::with_capacity(BACKDROP_CACHE_CAP)))
}

/// Renders a song's procedural or AI background directly at `1920/scale_div x 1080/scale_div`
/// into a `slint::Image`, using an in-memory LRU cache to avoid redundant work.
/// If `in_memory_ai_png` is provided for an `ai` theme song, decodes it directly before save.
pub fn render_song_backdrop(
    song: &Song,
    scale_div: usize,
    in_memory_ai_png: Option<&[u8]>,
) -> Option<Image> {
    let div = scale_div.max(1);
    let dst_w = (background::WIDTH / div).max(1);
    let dst_h = (background::HEIGHT / div).max(1);

    if background::kind_of(song) == background::Kind::Ai {
        if let Some(png_bytes) = in_memory_ai_png {
            let (w, h, raw) = background::decode(png_bytes).ok()?;
            let rgb = background::fit_to_size(w, h, &raw, dst_w, dst_h);
            let buf =
                SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(&rgb, dst_w as u32, dst_h as u32);
            return Some(Image::from_rgb8(buf));
        }
    }

    let resolved = SongTheme::default().for_song(song);
    let key = background::cache_key(song, &resolved)?;
    let cache_key = (key, dst_w, dst_h);

    if let Ok(mut guard) = backdrop_cache().lock() {
        if let Some(pos) = guard.iter().position(|(k, _)| k == &cache_key) {
            if let Some(entry) = guard.remove(pos) {
                let rgb = Arc::clone(&entry.1);
                guard.push_front(entry);
                let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                    &rgb,
                    dst_w as u32,
                    dst_h as u32,
                );
                return Some(Image::from_rgb8(buf));
            }
        }
    }

    let rgb = Arc::new(background::render_scaled(song, &resolved, dst_w, dst_h)?);
    if let Ok(mut guard) = backdrop_cache().lock() {
        guard.push_front((cache_key, Arc::clone(&rgb)));
        while guard.len() > BACKDROP_CACHE_CAP {
            guard.pop_back();
        }
    }
    let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(&rgb, dst_w as u32, dst_h as u32);
    Some(Image::from_rgb8(buf))
}

pub fn karaoke_lines_model(verse: &Verse, time: f64) -> ModelRc<KaraokeLineItem> {
    let lines: Vec<KaraokeLineItem> = split_karaoke_lines(verse, time)
        .into_iter()
        .map(|l| {
            let words: Vec<KaraokeWordItem> = l
                .words
                .into_iter()
                .map(|w| KaraokeWordItem {
                    text: w.text.into(),
                    fill: w.fill,
                    gap_after: w.gap_after,
                })
                .collect();
            KaraokeLineItem {
                is_rtl: l.is_rtl,
                words: ModelRc::new(VecModel::from(words)),
            }
        })
        .collect();
    ModelRc::new(VecModel::from(lines))
}

pub fn song_to_item(song: &Song) -> SongItem {
    let resolved = SongTheme::default().for_song(song);
    let timed_count = song.verses.iter().filter(|v| v.is_timed()).count() as i32;
    let has_word_timing = song.verses.iter().any(verse_has_words);
    let dur = song.duration.unwrap_or(0.0);
    let bpm_val = song.bpm.value();
    SongItem {
        id: song.id.clone().into(),
        title: song.title().into(),
        artist: song.artist().into(),
        duration_text: if dur > 0.0 {
            format_mm_ss(dur).into()
        } else {
            "".into()
        },
        duration_sec: dur as f32,
        verse_count: song.verses.len() as i32,
        timed_count,
        has_audio: song.has_audio.unwrap_or(false),
        has_singer: song.has_singer.unwrap_or(false),
        has_word_timing,
        is_video: song.source.as_deref() == Some("video"),
        bpm_text: bpm_val
            .map(|b| format!("{} BPM", b.round() as i64))
            .unwrap_or_default()
            .into(),
        has_bpm: bpm_val.is_some(),
        theme_name: song.theme.clone().unwrap_or_else(|| "blank".into()).into(),
        bg_color: parse_slint_color(&resolved.bg_color, Color::from_rgb_u8(11, 17, 32)),
        title_color: parse_slint_color(&resolved.title_color, Color::from_rgb_u8(56, 189, 248)),
    }
}

// ---------------------------------------------------------------------------
// State Structs
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub enum ExportTarget {
    Song(String),
    Performance(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SearchTarget {
    StudioKaraoke,
    StudioSinger,
    VideoImport,
}

pub struct StudioState {
    pub song: Song,
    pub converting_video: bool,
    pub audio_mode: String,
    pub karaoke_bytes: Option<(Vec<u8>, String, String)>, // (bytes, ext, display_name)
    pub singer_bytes: Option<(Vec<u8>, String, String)>,  // (bytes, ext, display_name)
    pub singer_recorded: bool,
    pub karaoke_from_singer: bool,
    pub recording_trim_seconds: Option<f64>,
    pub ai_bg_png: Option<Vec<u8>>,
    pub transcript: Option<Value>,
    pub cut: AudioCut,
    pub player: AudioPlayer,
    pub mic: MicCapture,
    pub mic_devices: Vec<String>,
    pub mic_index: usize,
    pub is_recording: bool,
    pub vocals_progress: Option<Arc<Mutex<(f32, String)>>>,
    pub expanded_verse: Option<usize>,
    pub selected_word: Option<usize>,
    pub bg_cache_key: Option<String>,
    pub cached_bg: Option<Image>,
}

impl Default for StudioState {
    fn default() -> Self {
        Self {
            song: Song::default(),
            converting_video: false,
            audio_mode: "singer_only".into(),
            karaoke_bytes: None,
            singer_bytes: None,
            singer_recorded: false,
            karaoke_from_singer: false,
            recording_trim_seconds: None,
            ai_bg_png: None,
            transcript: None,
            cut: AudioCut::default(),
            player: AudioPlayer::new(),
            mic: MicCapture::new(),
            mic_devices: vec![DEFAULT_MIC_LABEL.into()],
            mic_index: 0,
            is_recording: false,
            vocals_progress: None,
            expanded_verse: None,
            selected_word: None,
            bg_cache_key: None,
            cached_bg: None,
        }
    }
}

#[derive(Default)]
pub struct SetlistState {
    pub editor_open: bool,
    pub perf_id: String,
    pub title: String,
    pub date: String,
    pub song_ids: Vec<String>,
    pub perf_search: String,
    pub available_search: String,
}

pub struct StageState {
    pub open: bool,
    pub songs: Vec<Song>,
    pub song_index: usize,
    pub verse_index: usize,
    pub auto_sync: bool,
    pub player: AudioPlayer,
    pub video: VideoPlayer,
    pub cached_bg_song_id: Option<String>,
    pub cached_bg: Option<Image>,
}

impl Default for StageState {
    fn default() -> Self {
        Self {
            open: false,
            songs: Vec::new(),
            song_index: 0,
            verse_index: 0,
            auto_sync: true,
            player: AudioPlayer::new(),
            video: VideoPlayer::new(),
            cached_bg_song_id: None,
            cached_bg: None,
        }
    }
}

#[derive(Default)]
pub struct QuickPreviewState {
    pub open: bool,
    pub song: Option<Song>,
    pub player: AudioPlayer,
    pub video: VideoPlayer,
    pub cached_bg: Option<Image>,
}

#[derive(Default)]
pub struct AppState {
    pub interactive_dialogs: bool,
    pub library_search: String,
    pub studio: StudioState,
    pub setlist: SetlistState,
    pub stage: StageState,
    pub preview: QuickPreviewState,
    pub pending_export: Option<ExportTarget>,
    pub pending_search: Option<SearchTarget>,
    pub video_import_file: Option<PathBuf>,
    pub csv_file: Option<PathBuf>,
    pub csv_progress: Arc<Mutex<CsvProgress>>,
    pub csv_cancel: Arc<AtomicBool>,
    pub bpm_edit_song_id: Option<String>,
    pub color_picker_field: Option<String>,
    pub review_entries: Vec<ReviewWordEntry>,
    pub active_video_progress: Option<video::Progress>,
    pub update_dismissed: bool,
    pub toast_until: Option<Instant>,
    pub last_bpm_poll: Option<Instant>,
}

// ---------------------------------------------------------------------------
// UI Synchronization Helpers
// ---------------------------------------------------------------------------

pub fn show_toast(ui: &AppWindow, state: &mut AppState, msg: impl Into<String>, kind: &str) {
    ui.set_toast_message(msg.into().into());
    ui.set_toast_kind(kind.into());
    ui.set_toast_visible(true);
    state.toast_until = Some(Instant::now() + Duration::from_secs(4));
}

pub fn refresh_library(ui: &AppWindow, state: &AppState) {
    let all = storage::list_songs(None);
    ui.set_library_total_count(all.len() as i32);
    let needle = state.library_search.trim();
    let filtered = if needle.is_empty() {
        all
    } else {
        storage::list_songs(Some(needle))
    };
    let items: Vec<SongItem> = filtered.iter().map(song_to_item).collect();
    ui.set_songs(ModelRc::new(VecModel::from(items)));
}

pub fn sync_studio_ui(ui: &AppWindow, state: &mut AppState, sync_text_fields: bool) {
    let duration = if state.studio.player.duration() > 0.0 {
        state.studio.player.duration()
    } else {
        state.studio.song.duration.unwrap_or_else(|| {
            state
                .studio
                .song
                .verses
                .iter()
                .filter_map(|v| v.end_time.or(v.start_time.map(|s| s + 5.0)))
                .fold(0.0_f64, f64::max)
                .max(30.0)
        })
    };

    let song = &state.studio.song;
    let resolved = SongTheme::default().for_song(song);
    let hl_hex = highlight_color(song, &resolved.text_color);

    ui.set_studio_song_id(song.id.clone().into());
    ui.set_studio_converting_video(state.studio.converting_video);
    if sync_text_fields {
        ui.set_studio_title(song.title().into());
        ui.set_studio_artist(song.artist().into());
        let raw = song
            .verses
            .iter()
            .map(|v| v.text())
            .collect::<Vec<_>>()
            .join("\n\n");
        ui.set_studio_raw_lyrics(raw.into());
    }

    // Audio mode & track statuses
    ui.set_studio_audio_mode(state.studio.audio_mode.clone().into());
    let has_karaoke = state.studio.karaoke_bytes.is_some()
        || song.has_audio.unwrap_or(false)
        || state.studio.player.has_pcm();
    let has_singer = state.studio.singer_bytes.is_some() || song.has_singer.unwrap_or(false);
    ui.set_studio_has_audio(has_karaoke);
    ui.set_studio_has_singer(has_singer);

    let karaoke_status = if let Some((_, _, name)) = &state.studio.karaoke_bytes {
        format!("מוכן: {} ({})", name, format_mm_ss(duration))
    } else if song.has_audio.unwrap_or(false) {
        format!(
            "שמור: {} ({})",
            song.audio_filename.as_deref().unwrap_or("audio.mp3"),
            format_mm_ss(duration)
        )
    } else {
        "לא נטען שמע".into()
    };
    ui.set_studio_karaoke_status(karaoke_status.into());

    let singer_status = if let Some((_, _, name)) = &state.studio.singer_bytes {
        format!("מוכן: {}", name)
    } else if song.has_singer.unwrap_or(false) {
        "גרסת זמר שמורה".into()
    } else {
        "לא נטענה גרסת זמר".into()
    };
    ui.set_studio_singer_status(singer_status.into());

    // Mic UI
    let mic_name = state
        .studio
        .mic_devices
        .get(state.studio.mic_index)
        .cloned()
        .unwrap_or_else(|| DEFAULT_MIC_LABEL.into());
    ui.set_studio_mic_name(mic_name.into());
    ui.set_studio_is_recording(state.studio.is_recording);
    if let Some(trim_s) = state.studio.recording_trim_seconds {
        ui.set_studio_show_record_trim(true);
        ui.set_studio_record_trim_label(
            format!("ההקלטה הסתיימה ב-{} (קצר מהקריוקי)", format_mm_ss(trim_s)).into(),
        );
    } else {
        ui.set_studio_show_record_trim(false);
    }

    // Song visual theme & colors
    let theme_name = song.theme.as_deref().unwrap_or("blank");
    ui.set_studio_song_theme(theme_name.into());
    let bg_color = parse_slint_color(&resolved.bg_color, Color::from_rgb_u8(11, 17, 32));
    let text_color = parse_slint_color(&resolved.text_color, Color::from_rgb_u8(255, 255, 255));
    let title_color = parse_slint_color(&resolved.title_color, Color::from_rgb_u8(56, 189, 248));
    let hl_color = parse_slint_color(&hl_hex, Color::from_rgb_u8(255, 216, 77));
    let accent_hex = match theme_name {
        "spotlight" => song
            .light_color
            .as_deref()
            .filter(|c| is_hex_color(c))
            .unwrap_or(&resolved.title_color)
            .to_uppercase(),
        _ => song
            .glow_color
            .as_deref()
            .filter(|c| is_hex_color(c))
            .unwrap_or(&resolved.title_color)
            .to_uppercase(),
    };
    let accent_color = parse_slint_color(&accent_hex, title_color);

    ui.set_studio_bg_hex(resolved.bg_color.clone().into());
    ui.set_studio_text_hex(resolved.text_color.clone().into());
    ui.set_studio_title_hex(resolved.title_color.clone().into());
    ui.set_studio_accent_hex(accent_hex.into());
    ui.set_studio_bg_color(bg_color);
    ui.set_studio_text_color(text_color);
    ui.set_studio_title_color(title_color);
    ui.set_studio_accent_color(accent_color);
    ui.set_studio_highlight_color(hl_color);
    ui.set_studio_text_bg_on(resolved.text_bg_color.is_some());
    ui.set_studio_text_bg_color(
        resolved
            .text_bg_color
            .as_deref()
            .map(|c| parse_slint_color(c, Color::from_rgb_u8(0, 0, 0)))
            .unwrap_or_else(|| Color::from_rgb_u8(0, 0, 0)),
    );
    ui.set_studio_stage_brightness(song.stage_brightness.unwrap_or(45.0) as f32);

    // Real backdrop rendering (cached by key)
    let key =
        if background::kind_of(song) == background::Kind::Ai && state.studio.ai_bg_png.is_some() {
            Some(format!(
                "ai-mem:{}",
                state.studio.ai_bg_png.as_ref().map_or(0, Vec::len)
            ))
        } else {
            background::cache_key(song, &resolved)
        };
    if key != state.studio.bg_cache_key {
        state.studio.bg_cache_key = key.clone();
        state.studio.cached_bg = if key.is_some() {
            render_song_backdrop(song, 4, state.studio.ai_bg_png.as_deref())
        } else {
            None
        };
    }
    if let Some(img) = &state.studio.cached_bg {
        ui.set_studio_has_preview_bg(true);
        ui.set_studio_preview_bg(img.clone());
    } else {
        ui.set_studio_has_preview_bg(false);
    }

    // Transcript flag
    let has_tr = state.studio.transcript.is_some() || song.has_transcript.unwrap_or(false);
    ui.set_studio_has_transcript(has_tr);

    // Audio cut state
    let cut_active = state.studio.cut.is_active(duration);
    ui.set_studio_has_cut(cut_active);
    if cut_active && duration > 0.0 {
        let to = state.studio.cut.effective_to(duration);
        ui.set_studio_cut_start_ratio((state.studio.cut.from / duration) as f32);
        ui.set_studio_cut_width_ratio(((to - state.studio.cut.from).max(0.0) / duration) as f32);
        ui.set_studio_cut_status(
            format!(
                "נשמר: {} – {} ({})",
                format_mm_ss(state.studio.cut.from),
                format_mm_ss(to),
                format_mm_ss(to - state.studio.cut.from)
            )
            .into(),
        );
    } else {
        ui.set_studio_cut_start_ratio(0.0);
        ui.set_studio_cut_width_ratio(1.0);
        ui.set_studio_cut_status("".into());
    }

    // Transport & live karaoke preview
    let is_playing = state.studio.player.is_playing();
    let t = state.studio.player.current_time();
    ui.set_studio_is_playing(is_playing);
    ui.set_studio_current_time(t as f32);
    ui.set_studio_duration(duration as f32);
    ui.set_studio_time_display(
        format!(
            "{} / {}",
            format_mm_ss_tenths(t),
            format_mm_ss_tenths(duration)
        )
        .into(),
    );

    let active_idx = active_verse_index(&state.studio.song.verses, t);
    let next_tap_idx = first_untimed_index(&state.studio.song.verses);

    let preview_verse_idx = active_idx.or(if state.studio.song.verses.is_empty() {
        None
    } else {
        Some(0)
    });
    if let Some(vi) = preview_verse_idx {
        let v = &state.studio.song.verses[vi];
        ui.set_studio_preview_lyrics(v.text().into());
        let has_words = verse_has_words(v);
        ui.set_studio_preview_has_words(has_words);
        if has_words {
            ui.set_studio_preview_karaoke_lines(karaoke_lines_model(v, t));
        } else {
            ui.set_studio_preview_karaoke_lines(ModelRc::default());
        }
        let next = state
            .studio
            .song
            .verses
            .get(vi + 1)
            .and_then(|nv| nv.text().lines().next())
            .unwrap_or("");
        ui.set_studio_preview_next(next.into());
    } else {
        ui.set_studio_preview_lyrics("המילים יופיעו כאן בזמן אמת...".into());
        ui.set_studio_preview_has_words(false);
        ui.set_studio_preview_karaoke_lines(ModelRc::default());
        ui.set_studio_preview_next("".into());
    }

    // Word editor drawer state
    if let Some(ev) = state.studio.expanded_verse {
        if let Some(verse) = state.studio.song.verses.get(ev) {
            if verse_has_words(verse) {
                let fw = flat_words(verse);
                let sel = state.studio.selected_word.filter(|&i| i < fw.len());
                state.studio.selected_word = sel;
                ui.set_studio_word_editor_verse(ev as i32);
                ui.set_studio_selected_word_index(sel.map(|i| i as i32).unwrap_or(-1));
                ui.set_studio_selected_word_info(
                    sel.and_then(|i| fw.get(i))
                        .map(|w| format!("{} · {}", w.text, format_mm_ss_tenths(w.start_time)))
                        .unwrap_or_default()
                        .into(),
                );
                // Display RTL order if Hebrew verse
                let is_rtl = storage::detect_language(verse.text()) == "he";
                let mut chips: Vec<WordChipItem> = fw
                    .iter()
                    .map(|w| WordChipItem {
                        flat_index: w.flat_index as i32,
                        text: w.text.clone().into(),
                        time_text: format_mm_ss_tenths(w.start_time).into(),
                        is_selected: sel == Some(w.flat_index),
                        is_sung: t >= w.start_time,
                    })
                    .collect();
                if is_rtl {
                    chips.reverse();
                }
                ui.set_studio_word_chips(ModelRc::new(VecModel::from(chips)));
            } else {
                state.studio.expanded_verse = None;
                state.studio.selected_word = None;
                ui.set_studio_word_editor_verse(-1);
                ui.set_studio_selected_word_index(-1);
            }
        } else {
            state.studio.expanded_verse = None;
            state.studio.selected_word = None;
            ui.set_studio_word_editor_verse(-1);
            ui.set_studio_selected_word_index(-1);
        }
    } else {
        ui.set_studio_word_editor_verse(-1);
        ui.set_studio_selected_word_index(-1);
    }

    // Verses list
    let verse_items: Vec<VerseItem> = state
        .studio
        .song
        .verses
        .iter()
        .enumerate()
        .map(|(idx, v)| {
            let preview_line = v
                .text()
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" / ");
            VerseItem {
                index: idx as i32,
                text: v.text().into(),
                preview_line: preview_line.into(),
                start_text: v
                    .start_time
                    .map(format_mm_ss_tenths)
                    .unwrap_or_default()
                    .into(),
                end_text: v
                    .end_time
                    .map(format_mm_ss_tenths)
                    .unwrap_or_default()
                    .into(),
                is_timed: v.is_timed(),
                has_words: verse_has_words(v),
                is_active: active_idx == Some(idx),
                is_next_tap: next_tap_idx == Some(idx),
                is_expanded: state.studio.expanded_verse == Some(idx),
            }
        })
        .collect();

    ui.set_studio_verse_count(verse_items.len() as i32);
    ui.set_studio_verses(ModelRc::new(VecModel::from(verse_items)));
}

pub fn refresh_performances_list(ui: &AppWindow, state: &AppState) {
    let needle = py::lower(state.setlist.perf_search.trim());
    let perfs = storage::list_performances();
    let mut items = Vec::new();
    for p in perfs {
        let id = py::get_str(&p, "id", "").to_string();
        let title = py::get_str(&p, "title", "הופעה ללא שם").to_string();
        let date = py::get_str(&p, "date", "").to_string();
        if !needle.is_empty()
            && !py::lower(&title).contains(&needle)
            && !py::lower(&date).contains(&needle)
        {
            continue;
        }
        let song_ids = p
            .get("song_ids")
            .and_then(Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        let full = storage::get_performance(&id);
        let total_dur = full
            .as_ref()
            .and_then(|f| f.get("total_duration"))
            .and_then(py::float)
            .unwrap_or(0.0);
        items.push(PerfListItem {
            id: id.into(),
            title: title.into(),
            date: date.into(),
            song_count: song_ids as i32,
            duration_text: format_minutes_he(total_dur).into(),
        });
    }
    ui.set_performances(ModelRc::new(VecModel::from(items)));
}

pub fn sync_setlist_editor(ui: &AppWindow, state: &AppState, sync_text_fields: bool) {
    ui.set_setlist_editor_open(state.setlist.editor_open);
    ui.set_current_perf_id(state.setlist.perf_id.clone().into());
    if sync_text_fields {
        ui.set_perf_title(state.setlist.title.clone().into());
        ui.set_perf_date(state.setlist.date.clone().into());
    }

    let all_songs = storage::list_songs(None);
    let by_id: HashMap<String, Song> = all_songs
        .iter()
        .map(|s| (s.id.clone(), s.clone()))
        .collect();
    let in_queue: HashSet<&str> = state.setlist.song_ids.iter().map(String::as_str).collect();

    let mut queue_items = Vec::new();
    let mut total_dur = 0.0;
    for (idx, sid) in state.setlist.song_ids.iter().enumerate() {
        if let Some(song) = by_id.get(sid) {
            let dur = song.duration.unwrap_or(0.0);
            total_dur += dur;
            let bpm_val = song.bpm.value();
            queue_items.push(PerfSongItem {
                id: song.id.clone().into(),
                index: idx as i32,
                title: song.title().into(),
                artist: song.artist().into(),
                duration_text: format_mm_ss(dur).into(),
                bpm_text: bpm_val
                    .map(|b| format!("{} BPM", b.round() as i64))
                    .unwrap_or_default()
                    .into(),
                has_bpm: bpm_val.is_some(),
                is_video: song.source.as_deref() == Some("video"),
            });
        }
    }
    ui.set_perf_song_count(queue_items.len() as i32);
    ui.set_perf_duration_text(format_minutes_he(total_dur).into());
    ui.set_perf_queue(ModelRc::new(VecModel::from(queue_items)));

    let needle = py::lower(state.setlist.available_search.trim());
    let avail_items: Vec<AvailableSongItem> = all_songs
        .iter()
        .filter(|s| {
            needle.is_empty()
                || py::lower(s.title()).contains(&needle)
                || py::lower(s.artist()).contains(&needle)
        })
        .map(|s| {
            let bpm_val = s.bpm.value();
            AvailableSongItem {
                id: s.id.clone().into(),
                title: s.title().into(),
                artist: s.artist().into(),
                duration_text: format_mm_ss(s.duration.unwrap_or(0.0)).into(),
                bpm_text: bpm_val
                    .map(|b| format!("{} BPM", b.round() as i64))
                    .unwrap_or_default()
                    .into(),
                has_bpm: bpm_val.is_some(),
                in_setlist: in_queue.contains(s.id.as_str()),
                is_video: s.source.as_deref() == Some("video"),
            }
        })
        .collect();
    ui.set_setlist_available_songs(ModelRc::new(VecModel::from(avail_items)));
}

pub fn persist_setlist(ui: &AppWindow, state: &mut AppState) {
    if state.setlist.song_ids.is_empty() && state.setlist.perf_id.is_empty() {
        ui.set_perf_save_status("הוסף שיר כדי לשמור".into());
        return;
    }
    let mut dict = Map::new();
    if !state.setlist.perf_id.is_empty() {
        dict.insert("id".into(), Value::String(state.setlist.perf_id.clone()));
    }
    let title = if state.setlist.title.trim().is_empty() {
        "הופעה ללא שם".to_string()
    } else {
        state.setlist.title.trim().to_string()
    };
    dict.insert("title".into(), Value::String(title));
    dict.insert(
        "date".into(),
        Value::String(state.setlist.date.trim().to_string()),
    );
    dict.insert(
        "song_ids".into(),
        Value::Array(
            state
                .setlist
                .song_ids
                .iter()
                .map(|s| Value::String(s.clone()))
                .collect(),
        ),
    );
    match storage::save_performance(dict) {
        Ok(saved) => {
            if let Some(id) = saved.get("id").and_then(Value::as_str) {
                state.setlist.perf_id = id.to_string();
                ui.set_current_perf_id(id.into());
            }
            ui.set_perf_save_status("✓ נשמר אוטומטית".into());
        }
        Err(e) => {
            show_toast(ui, state, format!("שגיאה בשמירת ההופעה: {}", e), "error");
        }
    }
}

pub fn load_stage_song_media(state: &mut AppState, autoplay: bool) {
    state.stage.player.clear();
    state.stage.video.stop();
    let Some(song) = state.stage.songs.get(state.stage.song_index).cloned() else {
        return;
    };
    let fallback_dur = song.duration.unwrap_or(30.0);
    let is_video = song.source.as_deref() == Some("video");
    if is_video {
        if let Some(vpath) = storage::video_path(&song.id) {
            state.stage.player.load_video_async(&vpath, fallback_dur);
            if !state.stage.player.has_native_video() {
                state.stage.video.open(&vpath);
            }
        } else {
            state.stage.player.set_silence_duration(fallback_dur);
        }
    } else if let Some(apath) = song.audio_path.as_deref().map(PathBuf::from) {
        state.stage.player.load_file_async(&apath, fallback_dur);
    } else {
        state.stage.player.set_silence_duration(fallback_dur);
    }
    if autoplay {
        state.stage.player.play();
    }
}

pub fn sync_stage_ui(ui: &AppWindow, state: &mut AppState) {
    ui.set_stage_open(state.stage.open);
    if !state.stage.open || state.stage.songs.is_empty() {
        return;
    }
    let song_idx = state.stage.song_index.min(state.stage.songs.len() - 1);
    state.stage.song_index = song_idx;
    let song = state.stage.songs[song_idx].clone();
    let resolved = SongTheme::default().for_song(&song);
    let hl_hex = highlight_color(&song, &resolved.text_color);
    let is_video = song.source.as_deref() == Some("video");
    let t = state.stage.player.current_time();
    let dur = state
        .stage
        .player
        .duration()
        .max(song.duration.unwrap_or(1.0))
        .max(1.0);

    ui.set_stage_is_video_song(is_video);
    if is_video {
        let frame = if state.stage.player.has_native_video() {
            state.stage.player.current_video_frame()
        } else {
            state.stage.video.set_time(t, false);
            state.stage.video.current_image()
        };
        if let Some(img) = frame {
            ui.set_stage_has_video_frame(true);
            ui.set_stage_video_frame(img);
        } else {
            ui.set_stage_has_video_frame(false);
        }
    } else {
        ui.set_stage_has_video_frame(false);
    }

    let v_idx = if state.stage.auto_sync {
        active_verse_index(&song.verses, t).unwrap_or(0)
    } else {
        state
            .stage
            .verse_index
            .min(song.verses.len().saturating_sub(1))
    };
    state.stage.verse_index = v_idx;

    ui.set_stage_title(song.title().into());
    ui.set_stage_artist(song.artist().into());
    ui.set_stage_verse_counter(if song.verses.is_empty() || is_video {
        "".into()
    } else {
        format!("({}/{})", v_idx + 1, song.verses.len()).into()
    });

    if let Some(v) = song.verses.get(v_idx) {
        ui.set_stage_lyrics(v.text().into());
        let has_words = verse_has_words(v);
        ui.set_stage_has_word_highlight(has_words);
        if has_words {
            ui.set_stage_karaoke_lines(karaoke_lines_model(v, t));
        } else {
            ui.set_stage_karaoke_lines(ModelRc::default());
        }
        let next = song
            .verses
            .get(v_idx + 1)
            .and_then(|nv| nv.text().lines().next())
            .unwrap_or("");
        ui.set_stage_next_preview(next.into());
    } else {
        ui.set_stage_lyrics("אין בתים בשיר זה".into());
        ui.set_stage_has_word_highlight(false);
        ui.set_stage_karaoke_lines(ModelRc::default());
        ui.set_stage_next_preview("".into());
    }

    ui.set_stage_bg_color(parse_slint_color(
        &resolved.bg_color,
        Color::from_rgb_u8(11, 17, 32),
    ));
    ui.set_stage_text_color(parse_slint_color(
        &resolved.text_color,
        Color::from_rgb_u8(255, 255, 255),
    ));
    ui.set_stage_title_color(parse_slint_color(
        &resolved.title_color,
        Color::from_rgb_u8(56, 189, 248),
    ));
    ui.set_stage_highlight_color(parse_slint_color(&hl_hex, Color::from_rgb_u8(255, 216, 77)));
    ui.set_stage_text_bg_on(resolved.text_bg_color.is_some());
    ui.set_stage_text_bg_color(
        resolved
            .text_bg_color
            .as_deref()
            .map(|c| parse_slint_color(c, Color::from_rgb_u8(0, 0, 0)))
            .unwrap_or_else(|| Color::from_rgb_u8(0, 0, 0)),
    );

    if !is_video {
        let bg_id = format!(
            "{}:{}",
            song.id,
            background::cache_key(&song, &resolved).unwrap_or_default()
        );
        if state.stage.cached_bg_song_id.as_deref() != Some(&bg_id) {
            state.stage.cached_bg_song_id = Some(bg_id);
            state.stage.cached_bg = render_song_backdrop(&song, 2, None);
        }
        if let Some(img) = &state.stage.cached_bg {
            ui.set_stage_has_bg_image(true);
            ui.set_stage_bg_image(img.clone());
        } else {
            ui.set_stage_has_bg_image(false);
        }
    } else {
        ui.set_stage_has_bg_image(false);
    }

    ui.set_stage_is_playing(state.stage.player.is_playing());
    ui.set_stage_auto_sync(state.stage.auto_sync);
    ui.set_stage_current_time(t as f32);
    ui.set_stage_duration(dur as f32);
    ui.set_stage_cur_time_text(format_mm_ss(t).into());
    ui.set_stage_dur_time_text(format_mm_ss(dur).into());
    ui.set_stage_has_prev_song(song_idx > 0);
    ui.set_stage_has_next_song(song_idx + 1 < state.stage.songs.len());
}

pub fn sync_preview_modal(ui: &AppWindow, state: &mut AppState) {
    ui.set_preview_modal_open(state.preview.open);
    if !state.preview.open {
        return;
    }
    let Some(song) = state.preview.song.clone() else {
        return;
    };
    let resolved = SongTheme::default().for_song(&song);
    let hl_hex = highlight_color(&song, &resolved.text_color);
    let is_video = song.source.as_deref() == Some("video");
    let t = state.preview.player.current_time();
    let dur = state
        .preview
        .player
        .duration()
        .max(song.duration.unwrap_or(1.0))
        .max(1.0);

    ui.set_preview_modal_title(song.title().into());
    ui.set_preview_modal_artist(song.artist().into());
    ui.set_preview_modal_is_video(is_video);
    ui.set_preview_modal_is_playing(state.preview.player.is_playing());
    ui.set_preview_modal_current_time(t as f32);
    ui.set_preview_modal_duration(dur as f32);
    ui.set_preview_modal_time_display(
        format!("{} / {}", format_mm_ss(t), format_mm_ss(dur)).into(),
    );

    if is_video {
        let frame = if state.preview.player.has_native_video() {
            state.preview.player.current_video_frame()
        } else {
            state.preview.video.set_time(t, false);
            state.preview.video.current_image()
        };
        if let Some(img) = frame {
            ui.set_preview_modal_has_video_frame(true);
            ui.set_preview_modal_video_frame(img);
        } else {
            ui.set_preview_modal_has_video_frame(false);
        }
    } else {
        ui.set_preview_modal_has_video_frame(false);
        ui.set_preview_modal_bg_color(parse_slint_color(
            &resolved.bg_color,
            Color::from_rgb_u8(11, 17, 32),
        ));
        ui.set_preview_modal_text_color(parse_slint_color(
            &resolved.text_color,
            Color::from_rgb_u8(255, 255, 255),
        ));
        ui.set_preview_modal_title_color(parse_slint_color(
            &resolved.title_color,
            Color::from_rgb_u8(56, 189, 248),
        ));
        ui.set_preview_modal_highlight_color(parse_slint_color(
            &hl_hex,
            Color::from_rgb_u8(255, 216, 77),
        ));
        if let Some(img) = &state.preview.cached_bg {
            ui.set_preview_modal_has_bg_image(true);
            ui.set_preview_modal_bg_image(img.clone());
        } else {
            ui.set_preview_modal_has_bg_image(false);
        }

        let vi = active_verse_index(&song.verses, t).unwrap_or(0);
        if let Some(v) = song.verses.get(vi) {
            ui.set_preview_modal_lyrics(v.text().into());
            let has_words = verse_has_words(v);
            ui.set_preview_modal_has_words(has_words);
            if has_words {
                ui.set_preview_modal_karaoke_lines(karaoke_lines_model(v, t));
            } else {
                ui.set_preview_modal_karaoke_lines(ModelRc::default());
            }
        } else {
            ui.set_preview_modal_lyrics("".into());
            ui.set_preview_modal_has_words(false);
            ui.set_preview_modal_karaoke_lines(ModelRc::default());
        }
    }
}

pub fn sync_transcript_review_modal(ui: &AppWindow, state: &AppState) {
    let total = state.review_entries.len();
    let mismatches = state.review_entries.iter().filter(|e| !e.matched).count();
    ui.set_tr_modal_summary(format!("{} מילים סה\"כ · {} שונות מהתמלול", total, mismatches).into());
    let items: Vec<TranscriptReviewItem> = state
        .review_entries
        .iter()
        .map(|e| TranscriptReviewItem {
            index: e.index as i32,
            verse_num: (e.verse_index + 1) as i32,
            heard: e.heard.clone().into(),
            lyric: e.lyric.clone().into(),
            edited: e.edited.clone().into(),
            time_text: e
                .start_time
                .map(format_mm_ss_tenths)
                .unwrap_or_default()
                .into(),
            matched: e.matched,
        })
        .collect();
    ui.set_tr_modal_items(ModelRc::new(VecModel::from(items)));
}
