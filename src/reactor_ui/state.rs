//! Cross-platform Elm-style state machine (`AppModel`, `Action`, `BgEvent`) for the
//! `windows-reactor` desktop UI.
//!
//! Keeps all business logic, playback coordination, live karaoke slide rendering, setlist
//! persistence, AI/export/import background jobs, and modal state completely independent of
//! WinUI so it compiles and runs full UI integration tests on both Linux and Windows.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use base64::Engine;
use serde_json::{Map, Value};

use crate::py::Dict;
use crate::song::{Bpm, Song, Verse};
use crate::theme::{is_hex_color, Theme as SongTheme};
use crate::{
    audio, auto_timing, bpm, config, csv_import, gemini_background, gemini_lyrics, karaoke_search,
    pptx, sample, storage, ui_settings, update, video, vocals, youtube,
};

use super::audio_player::{list_input_devices, mic_level_label, AudioPlayer, MicCapture};
use super::exports::{
    pick_audio_file, pick_csv_file, pick_video_file, reveal_in_file_manager,
    save_export_with_dialog,
};
use super::importers::{
    import_local_video, import_youtube_video, parse_search_results, run_csv_import_job,
    CsvProgress, SearchPick,
};
use super::media_bmp::StageSlideRenderer;
use super::palette::{Palette, RgbColor};
use super::verses::{
    active_verse_index, apply_auto_timing_response, apply_transcript_review,
    build_transcript_review, first_untimed_index, move_verse_start, reconcile_verses,
    set_word_start, split_lyrics_into_verses, AudioCut, ReviewWordEntry,
};
use super::video_player::VideoPlayer;

// ---------------------------------------------------------------------------
// Formatting helpers
// ---------------------------------------------------------------------------

pub fn format_mm_ss(seconds: f64) -> String {
    let s = seconds.max(0.0).floor() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

pub fn format_mm_ss_tenths(seconds: f64) -> String {
    let clamped = seconds.max(0.0);
    let mins = (clamped / 60.0).floor() as u64;
    let rem = clamped - (mins as f64) * 60.0;
    format!("{}:{:04.1}", mins, rem)
}

pub fn format_minutes_he(seconds: f64) -> String {
    let mins = (seconds.max(0.0) / 60.0).round() as u64;
    format!("{mins} דק'")
}

// ---------------------------------------------------------------------------
// Core navigation & modal types
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Library,
    Studio,
    Setlist,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportTarget {
    Song(String),
    Performance(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchTarget {
    Karaoke,
    Singer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorField {
    Bg,
    Text,
    Title,
    TextBg,
    Glow,
    Light,
    Highlight,
}

impl ColorField {
    pub fn label_he(self) -> &'static str {
        match self {
            Self::Bg => "צבע רקע",
            Self::Text => "צבע מילים",
            Self::Title => "צבע כותרת",
            Self::TextBg => "צבע תיבת טקסט",
            Self::Glow => "צבע זוהר",
            Self::Light => "צבע זרקור",
            Self::Highlight => "צבע הדגשה",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeleteTarget {
    Song { id: String, title: String },
    Performance { id: String, name: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActiveModal {
    None,
    QuickPreview,
    VideoImport,
    CsvImport,
    PptxExport,
    VideoExport,
    YoutubeSearch,
    ColorPicker,
    TranscriptReview,
    ConfirmDelete,
    Settings,
    ShortcutsHelp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAction {
    Space,
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    Escape,
    Enter,
}

#[derive(Clone, Debug)]
pub struct ToastState {
    pub message: String,
    pub kind: &'static str, // "info", "success", "error"
    pub expires_at: Instant,
}

// ---------------------------------------------------------------------------
// Sub-states
// ---------------------------------------------------------------------------

pub struct StudioState {
    pub editing_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub lyrics_text: String,
    pub verses: Vec<Verse>,
    pub selected_verse: Option<usize>,

    pub theme: String,
    pub bg_color: String,
    pub text_color: String,
    pub title_color: String,
    pub text_bg_color: String,
    pub glow_color: String,
    pub light_color: String,
    pub highlight_color: String,
    pub stage_brightness: f64,
    pub ai_bg_prompt: String,

    pub youtube_url: String,
    pub pending_audio: Option<(Vec<u8>, String)>,
    pub pending_singer: Option<(Vec<u8>, String)>,
    pub pending_ai_bg_png: Option<Vec<u8>>,
    pub pending_transcript: Option<Value>,
    pub has_existing_audio: bool,
    pub has_existing_singer: bool,
    pub has_existing_full_audio: bool,
    pub has_existing_bg: bool,

    pub duration: f64,
    pub current_time: f64,
    pub is_playing: bool,
    pub active_verse: Option<usize>,

    pub cut_enabled: bool,
    pub cut: AudioCut,

    pub busy_ai_lyrics: bool,
    pub busy_ai_bg: bool,
    pub busy_auto_timing: bool,
    pub busy_youtube: bool,
    pub busy_vocals: bool,
    pub vocals_status: String,
    pub vocals_progress: f64,

    pub mic_devices: Vec<String>,
    pub selected_mic: String,
    pub mic_monitoring: bool,
    pub mic_recording: bool,
    pub mic_level: f32,
    pub mic_label: String,
    pub mic_record_start: Option<Instant>,

    pub preview_bmp: Option<Arc<[u8]>>,
    pub slide_renderer: StageSlideRenderer,
    pub player: AudioPlayer,
    pub mic: MicCapture,
}

impl Default for StudioState {
    fn default() -> Self {
        let defaults = SongTheme::default();
        let devices = list_input_devices();
        let selected_mic = devices.first().cloned().unwrap_or_default();
        Self {
            editing_id: None,
            title: String::new(),
            artist: String::new(),
            lyrics_text: String::new(),
            verses: Vec::new(),
            selected_verse: None,

            theme: "aurora".into(),
            bg_color: defaults.bg_color,
            text_color: defaults.text_color,
            title_color: defaults.title_color,
            text_bg_color: String::new(),
            glow_color: "#38bdf8".into(),
            light_color: "#f59e0b".into(),
            highlight_color: "#f59e0b".into(),
            stage_brightness: 1.0,
            ai_bg_prompt: String::new(),

            youtube_url: String::new(),
            pending_audio: None,
            pending_singer: None,
            pending_ai_bg_png: None,
            pending_transcript: None,
            has_existing_audio: false,
            has_existing_singer: false,
            has_existing_full_audio: false,
            has_existing_bg: false,

            duration: 0.0,
            current_time: 0.0,
            is_playing: false,
            active_verse: None,

            cut_enabled: false,
            cut: AudioCut::default(),

            busy_ai_lyrics: false,
            busy_ai_bg: false,
            busy_auto_timing: false,
            busy_youtube: false,
            busy_vocals: false,
            vocals_status: String::new(),
            vocals_progress: 0.0,

            mic_devices: devices,
            selected_mic,
            mic_monitoring: false,
            mic_recording: false,
            mic_level: 0.0,
            mic_label: String::new(),
            mic_record_start: None,

            preview_bmp: None,
            slide_renderer: StageSlideRenderer::default(),
            player: AudioPlayer::new(),
            mic: MicCapture::new(),
        }
    }
}

impl StudioState {
    pub fn build_song_snapshot(&self) -> Song {
        let id = self.editing_id.clone().unwrap_or_default();
        Song {
            id,
            title: Some(self.title.trim().to_string()),
            artist: Some(self.artist.trim().to_string()),
            duration: (self.duration > 0.0).then_some(self.duration),
            verses: self.verses.clone(),
            youtube_url: (!self.youtube_url.trim().is_empty())
                .then(|| self.youtube_url.trim().to_string()),
            theme: Some(self.theme.clone()),
            bg_color: is_hex_color(&self.bg_color).then(|| self.bg_color.clone()),
            text_color: is_hex_color(&self.text_color).then(|| self.text_color.clone()),
            title_color: is_hex_color(&self.title_color).then(|| self.title_color.clone()),
            text_bg_color: is_hex_color(&self.text_bg_color).then(|| self.text_bg_color.clone()),
            glow_color: is_hex_color(&self.glow_color).then(|| self.glow_color.clone()),
            light_color: is_hex_color(&self.light_color).then(|| self.light_color.clone()),
            highlight_color: is_hex_color(&self.highlight_color)
                .then(|| self.highlight_color.clone()),
            stage_brightness: Some(self.stage_brightness),
            has_audio: Some(self.pending_audio.is_some() || self.has_existing_audio),
            has_singer: Some(self.pending_singer.is_some() || self.has_existing_singer),
            has_background: Some(self.pending_ai_bg_png.is_some() || self.has_existing_bg),
            has_full_audio: Some(self.has_existing_full_audio),
            ..Song::default()
        }
    }

    pub fn has_any_audio(&self) -> bool {
        self.pending_audio.is_some() || self.has_existing_audio || self.player.has_pcm()
    }
}

#[derive(Default)]
pub struct SetlistState {
    pub performances: Vec<Dict>,
    pub editing_id: Option<String>,
    pub name: String,
    pub date: String,
    pub description: String,
    pub song_ids: Vec<String>,
    pub picker_search: String,
}

pub struct StageState {
    pub open: bool,
    pub performance_name: String,
    pub songs: Vec<Song>,
    pub song_index: usize,
    pub is_video_song: bool,
    pub duration: f64,
    pub current_time: f64,
    pub is_playing: bool,
    pub active_verse: Option<usize>,
    pub frame_bmp: Option<Arc<[u8]>>,
    pub slide_renderer: StageSlideRenderer,
    pub player: AudioPlayer,
    pub video: VideoPlayer,
}

impl Default for StageState {
    fn default() -> Self {
        Self {
            open: false,
            performance_name: String::new(),
            songs: Vec::new(),
            song_index: 0,
            is_video_song: false,
            duration: 0.0,
            current_time: 0.0,
            is_playing: false,
            active_verse: None,
            frame_bmp: None,
            slide_renderer: StageSlideRenderer::default(),
            player: AudioPlayer::new(),
            video: VideoPlayer::new(),
        }
    }
}

impl StageState {
    pub fn current_song(&self) -> Option<&Song> {
        self.songs.get(self.song_index)
    }
}

pub struct QuickPreviewState {
    pub song: Option<Song>,
    pub is_video_song: bool,
    pub duration: f64,
    pub current_time: f64,
    pub is_playing: bool,
    pub frame_bmp: Option<Arc<[u8]>>,
    pub slide_renderer: StageSlideRenderer,
    pub player: AudioPlayer,
    pub video: VideoPlayer,
}

impl Default for QuickPreviewState {
    fn default() -> Self {
        Self {
            song: None,
            is_video_song: false,
            duration: 0.0,
            current_time: 0.0,
            is_playing: false,
            frame_bmp: None,
            slide_renderer: StageSlideRenderer::default(),
            player: AudioPlayer::new(),
            video: VideoPlayer::new(),
        }
    }
}

#[derive(Default)]
pub struct VideoImportModalState {
    pub mode_youtube: bool,
    pub youtube_url: String,
    pub local_path: Option<PathBuf>,
    pub title: String,
    pub artist: String,
    pub busy: bool,
    pub status: String,
}

pub struct CsvImportModalState {
    pub file_path: Option<PathBuf>,
    pub parsed_count: usize,
    pub busy: bool,
    pub progress: Arc<Mutex<CsvProgress>>,
    pub cancel: Arc<AtomicBool>,
}

impl Default for CsvImportModalState {
    fn default() -> Self {
        Self {
            file_path: None,
            parsed_count: 0,
            busy: false,
            progress: Arc::new(Mutex::new(CsvProgress::default())),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

pub struct PptxModalState {
    pub target: Option<ExportTarget>,
    pub wait_for_click: bool,
    pub word_animation: bool,
    pub busy: bool,
    pub last_output: Option<PathBuf>,
    pub status: String,
}

impl Default for PptxModalState {
    fn default() -> Self {
        Self {
            target: None,
            wait_for_click: false,
            word_animation: true,
            busy: false,
            last_output: None,
            status: String::new(),
        }
    }
}

pub struct VideoExportModalState {
    pub target: Option<ExportTarget>,
    pub fps: f64,
    pub busy: bool,
    pub progress: video::Progress,
    pub last_output: Option<PathBuf>,
    pub status: String,
}

impl Default for VideoExportModalState {
    fn default() -> Self {
        Self {
            target: None,
            fps: video::DEFAULT_FRAME_RATE,
            busy: false,
            progress: video::Progress::default(),
            last_output: None,
            status: String::new(),
        }
    }
}

pub struct YoutubeSearchModalState {
    pub target: SearchTarget,
    pub extra_query: String,
    pub busy: bool,
    pub results: Vec<SearchPick>,
    pub status: String,
}

impl Default for YoutubeSearchModalState {
    fn default() -> Self {
        Self {
            target: SearchTarget::Karaoke,
            extra_query: String::new(),
            busy: false,
            results: Vec::new(),
            status: String::new(),
        }
    }
}

pub struct ColorPickerModalState {
    pub field: ColorField,
    pub hex: String,
    pub color: RgbColor,
}

impl Default for ColorPickerModalState {
    fn default() -> Self {
        Self {
            field: ColorField::Bg,
            hex: "#0f172a".into(),
            color: RgbColor::rgb(0x0f, 0x17, 0x2a),
        }
    }
}

#[derive(Default)]
pub struct TranscriptReviewModalState {
    pub entries: Vec<ReviewWordEntry>,
    pub filter_changed_only: bool,
}

#[derive(Default)]
pub struct UpdateBannerState {
    pub available_version: Option<String>,
    pub state: String,
    pub dismissed: bool,
}

// ---------------------------------------------------------------------------
// Background job completion messages
// ---------------------------------------------------------------------------

pub enum BgEvent {
    StudioYoutubeAudio {
        result: Result<(Vec<u8>, f64, String, String), String>,
        for_singer: bool,
    },
    StudioAiLyrics(Result<String, String>),
    StudioAiBackground(Result<Vec<u8>, String>),
    StudioAutoTiming(Result<Map<String, Value>, String>),
    StudioVocalsProgress {
        status: String,
        fraction: f64,
    },
    StudioVocalsDone(Result<(Vec<u8>, f64), String>),
    YoutubeSearchDone(Result<Vec<SearchPick>, String>),
    VideoImportDone(Result<Box<Song>, String>),
    CsvImportDone,
    PptxExportDone(Result<PathBuf, String>),
    VideoExportDone(Result<PathBuf, String>),
}

// ---------------------------------------------------------------------------
// User / Timer Actions
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum Action {
    Tick,
    KeyPress(KeyAction),
    SelectTab(Tab),
    SetThemeMode(String),
    DismissToast,
    CloseModal,

    // Updates
    InstallUpdate,
    DismissUpdate,

    // Library
    SetLibrarySearch(String),
    RefreshLibrary,
    SeedSample,
    NewSong,
    EditSong(String),
    OpenQuickPreview(String),
    StartStageSingle(String),
    SetSongBpm {
        song_id: String,
        bpm_text: String,
    },
    OpenConfirmDelete(DeleteTarget),
    ConfirmDelete,

    // Studio fields & lyrics
    StudioSetTitle(String),
    StudioSetArtist(String),
    StudioSetLyrics(String),
    StudioSetTheme(String),
    StudioSetStageBrightness(f64),
    StudioSetAiBgPrompt(String),
    StudioSetYoutubeUrl(String),
    StudioOpenColorPicker(ColorField),
    StudioClearTextBg,

    // Studio audio, mic, vocals & AI
    StudioPickAudioFile,
    StudioDownloadYoutubeAudio,
    StudioOpenYoutubeSearch(SearchTarget),
    StudioSelectMicDevice(String),
    StudioToggleMicMonitor,
    StudioToggleMicRecord,
    StudioRunVocalRemoval,
    StudioRunAiLyrics,
    StudioRunAiBackground,
    StudioRunAutoTiming,
    StudioOpenTranscriptReview,

    // Studio transport, timing & cut
    StudioTogglePlay,
    StudioRewind,
    StudioSeek(f64),
    StudioTapSync,
    StudioStampVerse(usize),
    StudioJumpToVerse(usize),
    StudioNudgeVerse {
        verse_idx: usize,
        delta: f64,
    },
    StudioClearVerseTiming(usize),
    StudioSelectVerse(Option<usize>),
    StudioUpdateVerseText {
        verse_idx: usize,
        text: String,
    },
    StudioAddVerse,
    StudioRemoveVerse(usize),
    StudioNudgeWord {
        verse_idx: usize,
        word_idx: usize,
        delta: f64,
    },
    StudioToggleCut,
    StudioSetCutFrom(f64),
    StudioSetCutTo(f64),
    StudioMarkCutFromNow,
    StudioMarkCutToNow,
    StudioApplyCut,
    StudioRestoreFullAudio,
    StudioSave,

    // Setlist
    SetlistNew,
    SetlistSelect(String),
    SetlistSetName(String),
    SetlistSetDate(String),
    SetlistSetDescription(String),
    SetlistSetPickerSearch(String),
    SetlistAddSong(String),
    SetlistRemoveSong(usize),
    SetlistMoveSong {
        idx: usize,
        delta: isize,
    },
    SetlistSortByBpm,
    StartStageSetlist,

    // Live Stage
    StageTogglePlay,
    StageSeek(f64),
    StageStepVerse(isize),
    StageStepSong(isize),
    StageExit,

    // Quick Preview
    PreviewTogglePlay,
    PreviewSeek(f64),
    PreviewToFullscreen,

    // Modals: Video import
    OpenVideoImport,
    VideoImportSetModeYoutube(bool),
    VideoImportSetYoutubeUrl(String),
    VideoImportPickLocalFile,
    VideoImportSetTitle(String),
    VideoImportSetArtist(String),
    VideoImportSubmit,

    // Modals: CSV import
    OpenCsvImport,
    CsvImportPickFile,
    CsvImportStart,

    // Modals: PPTX & Video export
    OpenPptxExport(ExportTarget),
    PptxSetWaitForClick(bool),
    PptxSetWordAnimation(bool),
    PptxRunExport,
    OpenVideoExport(ExportTarget),
    VideoExportSetFps(f64),
    VideoExportRun,
    RevealExport(PathBuf),

    // Modals: YouTube search
    YoutubeSearchSetExtra(String),
    YoutubeSearchRun,
    YoutubeSearchPick(usize),

    // Modals: Color picker
    ColorPickerSetRgb(RgbColor),
    ColorPickerSetHex(String),
    ColorPickerApply,

    // Modals: Transcript review
    ReviewSetWordText {
        idx: usize,
        text: String,
    },
    ReviewUseHeard(usize),
    ReviewToggleChangedOnly,
    ReviewApply,

    // Modals: Settings & Help
    OpenSettings,
    OpenShortcutsHelp,
}

// ---------------------------------------------------------------------------
// Complete Application Model
// ---------------------------------------------------------------------------

pub struct AppModel {
    pub rt: tokio::runtime::Handle,
    pub interactive_dialogs: bool,

    pub theme_mode: String,
    pub active_tab: Tab,
    pub library_search: String,
    pub songs: Vec<Song>,
    pub songs_by_id: HashMap<String, Song>,

    pub studio: StudioState,
    pub setlist: SetlistState,
    pub stage: StageState,
    pub preview: QuickPreviewState,

    pub modal: ActiveModal,
    pub video_import: VideoImportModalState,
    pub csv_import: CsvImportModalState,
    pub pptx_modal: PptxModalState,
    pub video_export: VideoExportModalState,
    pub youtube_search: YoutubeSearchModalState,
    pub color_picker: ColorPickerModalState,
    pub transcript_review: TranscriptReviewModalState,
    pub confirm_delete: Option<DeleteTarget>,
    pub update_banner: UpdateBannerState,
    pub toast: Option<ToastState>,

    pub inbox: Arc<Mutex<Vec<BgEvent>>>,
}

impl AppModel {
    pub fn new(rt: tokio::runtime::Handle, interactive_dialogs: bool) -> Self {
        let theme_mode = ui_settings::theme();
        let mut model = Self {
            rt,
            interactive_dialogs,
            theme_mode,
            active_tab: Tab::Library,
            library_search: String::new(),
            songs: Vec::new(),
            songs_by_id: HashMap::new(),
            studio: StudioState::default(),
            setlist: SetlistState::default(),
            stage: StageState::default(),
            preview: QuickPreviewState::default(),
            modal: ActiveModal::None,
            video_import: VideoImportModalState::default(),
            csv_import: CsvImportModalState::default(),
            pptx_modal: PptxModalState::default(),
            video_export: VideoExportModalState::default(),
            youtube_search: YoutubeSearchModalState::default(),
            color_picker: ColorPickerModalState::default(),
            transcript_review: TranscriptReviewModalState::default(),
            confirm_delete: None,
            update_banner: UpdateBannerState::default(),
            toast: None,
            inbox: Arc::new(Mutex::new(Vec::new())),
        };
        model.reload_library();
        model.reload_performances();
        model.refresh_studio_preview_bmp();
        model
    }

    pub fn palette(&self) -> Palette {
        Palette::for_theme(&self.theme_mode)
    }

    /// True when the UI needs 60 fps ticks (active audio/video playback, recording, or jobs).
    pub fn needs_fast_tick(&self) -> bool {
        self.stage.open
            || self.modal == ActiveModal::QuickPreview
            || self.studio.is_playing
            || self.studio.mic_monitoring
            || self.studio.mic_recording
            || self.studio.busy_vocals
            || self.studio.busy_ai_lyrics
            || self.studio.busy_ai_bg
            || self.studio.busy_auto_timing
            || self.studio.busy_youtube
            || self.video_import.busy
            || self.csv_import.busy
            || self.pptx_modal.busy
            || self.video_export.busy
            || self.youtube_search.busy
    }

    pub fn show_toast(&mut self, msg: impl Into<String>, kind: &'static str) {
        self.toast = Some(ToastState {
            message: msg.into(),
            kind,
            expires_at: Instant::now() + std::time::Duration::from_secs(4),
        });
    }

    pub fn reload_library(&mut self) {
        let query = self.library_search.trim();
        let search = (!query.is_empty()).then_some(query);
        self.songs = storage::list_songs(search);
        // Keep full lookup map for setlist display even when library is filtered
        let all = if search.is_some() {
            storage::list_songs(None)
        } else {
            self.songs.clone()
        };
        self.songs_by_id = all.into_iter().map(|s| (s.id.clone(), s)).collect();
    }

    pub fn reload_performances(&mut self) {
        self.setlist.performances = storage::list_performances();
        if self.setlist.editing_id.is_none() {
            if let Some(first) = self.setlist.performances.first().cloned() {
                self.load_performance_into_editor(&first);
            }
        }
    }

    fn load_performance_into_editor(&mut self, perf: &Dict) {
        self.setlist.editing_id = perf.get("id").and_then(Value::as_str).map(String::from);
        self.setlist.name = perf
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        self.setlist.date = perf
            .get("date")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        self.setlist.description = perf
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        self.setlist.song_ids = perf
            .get("songs")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
    }

    fn persist_current_setlist(&mut self) {
        let mut perf = self
            .setlist
            .editing_id
            .as_deref()
            .and_then(storage::get_performance)
            .unwrap_or_default();
        if let Some(id) = &self.setlist.editing_id {
            perf.insert("id".into(), Value::String(id.clone()));
        }
        let name = if self.setlist.name.trim().is_empty() {
            "הופעה חדשה"
        } else {
            self.setlist.name.trim()
        };
        perf.insert("name".into(), Value::String(name.to_string()));
        perf.insert("date".into(), Value::String(self.setlist.date.clone()));
        perf.insert(
            "description".into(),
            Value::String(self.setlist.description.clone()),
        );
        perf.insert(
            "songs".into(),
            Value::Array(
                self.setlist
                    .song_ids
                    .iter()
                    .map(|id| Value::String(id.clone()))
                    .collect(),
            ),
        );
        match storage::save_performance(perf) {
            Ok(saved) => {
                self.setlist.editing_id = saved.get("id").and_then(Value::as_str).map(String::from);
                self.setlist.performances = storage::list_performances();
            }
            Err(e) => self.show_toast(format!("שגיאה בשמירת הופעה: {e}"), "error"),
        }
    }

    fn refresh_studio_preview_bmp(&mut self) {
        let song = self.studio.build_song_snapshot();
        let bmp = self.studio.slide_renderer.render_at(
            &song,
            self.studio.duration,
            self.studio.current_time,
            3,
            self.studio.pending_ai_bg_png.as_deref(),
        );
        self.studio.preview_bmp = bmp;
    }

    fn refresh_stage_frame(&mut self) {
        let Some(song) = self.stage.songs.get(self.stage.song_index).cloned() else {
            self.stage.frame_bmp = None;
            return;
        };
        if self.stage.is_video_song {
            if self.stage.player.has_native_video() {
                if let Some(frame) = self.stage.player.current_video_frame() {
                    self.stage.frame_bmp = Some(frame);
                }
            } else {
                self.stage.video.set_time(self.stage.current_time, false);
                if let Some(frame) = self.stage.video.current_frame_bmp() {
                    self.stage.frame_bmp = Some(frame);
                }
            }
        } else {
            self.stage.active_verse = active_verse_index(&song.verses, self.stage.current_time);
            self.stage.frame_bmp = self.stage.slide_renderer.render_at(
                &song,
                self.stage.duration,
                self.stage.current_time,
                2,
                None,
            );
        }
    }

    fn refresh_preview_frame(&mut self) {
        let Some(song) = self.preview.song.clone() else {
            self.preview.frame_bmp = None;
            return;
        };
        if self.preview.is_video_song {
            if self.preview.player.has_native_video() {
                if let Some(frame) = self.preview.player.current_video_frame() {
                    self.preview.frame_bmp = Some(frame);
                }
            } else {
                self.preview
                    .video
                    .set_time(self.preview.current_time, false);
                if let Some(frame) = self.preview.video.current_frame_bmp() {
                    self.preview.frame_bmp = Some(frame);
                }
            }
        } else {
            self.preview.frame_bmp = self.preview.slide_renderer.render_at(
                &song,
                self.preview.duration,
                self.preview.current_time,
                2,
                None,
            );
        }
    }

    fn load_song_into_studio(&mut self, song: Song) {
        self.studio.player.clear();
        self.studio.mic.stop();
        self.studio.slide_renderer.clear();

        let defaults = SongTheme::default();
        self.studio.editing_id = Some(song.id.clone());
        self.studio.title = song.title().to_string();
        self.studio.artist = song.artist().to_string();
        self.studio.verses = song.verses.clone();
        self.studio.lyrics_text = song
            .verses
            .iter()
            .map(|v| v.text().to_string())
            .collect::<Vec<_>>()
            .join("\n\n");
        self.studio.selected_verse = None;

        self.studio.theme = song.theme.clone().unwrap_or_else(|| "aurora".into());
        self.studio.bg_color = song
            .bg_color
            .clone()
            .filter(|c| is_hex_color(c))
            .unwrap_or(defaults.bg_color);
        self.studio.text_color = song
            .text_color
            .clone()
            .filter(|c| is_hex_color(c))
            .unwrap_or(defaults.text_color);
        self.studio.title_color = song
            .title_color
            .clone()
            .filter(|c| is_hex_color(c))
            .unwrap_or(defaults.title_color);
        self.studio.text_bg_color = song
            .text_bg_color
            .clone()
            .filter(|c| is_hex_color(c))
            .unwrap_or_default();
        self.studio.glow_color = song
            .glow_color
            .clone()
            .filter(|c| is_hex_color(c))
            .unwrap_or_else(|| "#38bdf8".into());
        self.studio.light_color = song
            .light_color
            .clone()
            .filter(|c| is_hex_color(c))
            .unwrap_or_else(|| "#f59e0b".into());
        self.studio.highlight_color = song
            .highlight_color
            .clone()
            .filter(|c| is_hex_color(c))
            .unwrap_or_else(|| "#f59e0b".into());
        self.studio.stage_brightness = song.stage_brightness.unwrap_or(1.0);

        self.studio.youtube_url = song.youtube_url.clone().unwrap_or_default();
        self.studio.pending_audio = None;
        self.studio.pending_singer = None;
        self.studio.pending_ai_bg_png = None;
        self.studio.pending_transcript = storage::read_transcript(&song.id);
        self.studio.has_existing_audio = song.has_audio.unwrap_or(false);
        self.studio.has_existing_singer = song.has_singer.unwrap_or(false);
        self.studio.has_existing_full_audio = song.has_full_audio.unwrap_or(false);
        self.studio.has_existing_bg = song.has_background.unwrap_or(false);

        self.studio.current_time = 0.0;
        self.studio.is_playing = false;
        self.studio.active_verse = None;
        self.studio.cut_enabled = false;

        let fallback_dur = song.duration.unwrap_or(0.0);
        if let Some(apath) = song_audio_disk_path(&song) {
            self.studio.player.load_file_async(&apath, fallback_dur);
            self.studio.duration = self.studio.player.duration().max(fallback_dur);
        } else if let Some(vpath) = storage::video_path(&song.id) {
            self.studio.player.load_file_async(&vpath, fallback_dur);
            self.studio.duration = self.studio.player.duration().max(fallback_dur);
        } else {
            self.studio.duration = fallback_dur;
            if fallback_dur > 0.0 {
                self.studio.player.set_silence_duration(fallback_dur);
            }
        }
        self.studio.cut = AudioCut::default();
        self.active_tab = Tab::Studio;
        self.refresh_studio_preview_bmp();
    }

    fn reset_studio(&mut self) {
        self.studio.player.clear();
        self.studio.mic.stop();
        self.studio = StudioState::default();
        self.active_tab = Tab::Studio;
        self.refresh_studio_preview_bmp();
    }

    fn load_stage_song_media(&mut self, autoplay: bool) {
        self.stage.player.clear();
        self.stage.video.stop();
        self.stage.slide_renderer.clear();
        self.stage.current_time = 0.0;
        self.stage.is_playing = false;
        self.stage.active_verse = None;
        self.stage.frame_bmp = None;

        let Some(song) = self.stage.songs.get(self.stage.song_index).cloned() else {
            return;
        };
        let fallback_dur = song.duration.unwrap_or(30.0).max(1.0);
        let vpath = if song.is_video() {
            storage::video_path(&song.id)
        } else {
            None
        };
        self.stage.is_video_song = vpath.is_some();

        if let Some(vp) = vpath {
            self.stage.player.load_video_async(&vp, fallback_dur);
            if !self.stage.player.has_native_video() {
                self.stage.video.open(&vp);
            }
            self.stage.duration = self.stage.player.duration().max(fallback_dur);
        } else if let Some(ap) = song_audio_disk_path(&song) {
            self.stage.player.load_file_async(&ap, fallback_dur);
            self.stage.duration = self.stage.player.duration().max(fallback_dur);
        } else {
            self.stage.player.set_silence_duration(fallback_dur);
            self.stage.duration = fallback_dur;
        }

        if autoplay {
            self.stage.player.play();
            self.stage.is_playing = true;
        }
        self.refresh_stage_frame();
    }

    fn start_preview_song(&mut self, song: Song) {
        self.studio.player.pause();
        self.studio.is_playing = false;
        self.preview.player.clear();
        self.preview.video.stop();
        self.preview.slide_renderer.clear();
        self.preview.current_time = 0.0;
        self.preview.frame_bmp = None;

        let fallback_dur = song.duration.unwrap_or(30.0).max(1.0);
        let vpath = if song.is_video() {
            storage::video_path(&song.id)
        } else {
            None
        };
        self.preview.is_video_song = vpath.is_some();

        if let Some(vp) = vpath {
            self.preview.player.load_video_async(&vp, fallback_dur);
            if !self.preview.player.has_native_video() {
                self.preview.video.open(&vp);
            }
            self.preview.duration = self.preview.player.duration().max(fallback_dur);
        } else if let Some(ap) = song_audio_disk_path(&song) {
            self.preview.player.load_file_async(&ap, fallback_dur);
            self.preview.duration = self.preview.player.duration().max(fallback_dur);
        } else {
            self.preview.player.set_silence_duration(fallback_dur);
            self.preview.duration = fallback_dur;
        }

        self.preview.song = Some(song);
        self.preview.player.play();
        self.preview.is_playing = true;
        self.modal = ActiveModal::QuickPreview;
        self.refresh_preview_frame();
    }

    fn close_preview(&mut self) {
        self.preview.player.clear();
        self.preview.video.stop();
        self.preview.slide_renderer.clear();
        self.preview.song = None;
        self.preview.is_playing = false;
        self.preview.frame_bmp = None;
    }

    /// Instant seamless handoff from Quick Preview to Fullscreen Live Stage with zero reload.
    fn promote_preview_to_stage(&mut self) {
        let Some(song) = self.preview.song.take() else {
            return;
        };
        self.stage.player.clear();
        self.stage.video.stop();

        self.stage.open = true;
        self.stage.performance_name = song.title().to_string();
        self.stage.songs = vec![song];
        self.stage.song_index = 0;
        self.stage.is_video_song = self.preview.is_video_song;
        self.stage.duration = self.preview.duration;
        self.stage.current_time = self.preview.current_time;
        self.stage.is_playing = self.preview.is_playing;
        self.stage.frame_bmp = self.preview.frame_bmp.take();

        std::mem::swap(&mut self.stage.player, &mut self.preview.player);
        std::mem::swap(&mut self.stage.video, &mut self.preview.video);
        std::mem::swap(
            &mut self.stage.slide_renderer,
            &mut self.preview.slide_renderer,
        );

        self.preview.is_playing = false;
        self.modal = ActiveModal::None;
        self.refresh_stage_frame();
    }

    /// Main Elm reducer — handles every user and timer action.
    pub fn dispatch(&mut self, action: Action) {
        match action {
            Action::Tick => self.handle_tick(),
            Action::KeyPress(key) => self.handle_key(key),
            Action::SelectTab(tab) => {
                if tab != Tab::Studio && self.studio.is_playing {
                    self.studio.player.pause();
                    self.studio.is_playing = false;
                }
                self.active_tab = tab;
                if tab == Tab::Library {
                    self.reload_library();
                } else if tab == Tab::Setlist {
                    self.reload_performances();
                }
            }
            Action::SetThemeMode(mode) => {
                let normalized = match mode.as_str() {
                    "dark" | "light" | "original" => mode,
                    _ => "original".into(),
                };
                self.theme_mode = normalized.clone();
                let mut changes = Map::new();
                changes.insert("theme".into(), Value::String(normalized));
                let _ = ui_settings::update(changes);
            }
            Action::DismissToast => self.toast = None,
            Action::CloseModal => {
                if self.modal == ActiveModal::QuickPreview {
                    self.close_preview();
                }
                self.modal = ActiveModal::None;
                self.confirm_delete = None;
            }

            // Updates
            Action::InstallUpdate => {
                update::start_install();
                self.show_toast("מתקין עדכון...", "info");
            }
            Action::DismissUpdate => {
                self.update_banner.dismissed = true;
            }

            // Library
            Action::SetLibrarySearch(q) => {
                self.library_search = q;
                self.reload_library();
            }
            Action::RefreshLibrary => self.reload_library(),
            Action::SeedSample => {
                sample::seed_sample_data_if_empty();
                self.reload_library();
                self.reload_performances();
                self.show_toast("ספריית הדוגמה נטענה", "success");
            }
            Action::NewSong => self.reset_studio(),
            Action::EditSong(id) => {
                if let Some(song) = storage::get_song(&id) {
                    self.load_song_into_studio(song);
                } else {
                    self.show_toast("השיר לא נמצא", "error");
                }
            }
            Action::OpenQuickPreview(id) => {
                if let Some(song) = storage::get_song(&id) {
                    self.start_preview_song(song);
                } else {
                    self.show_toast("השיר לא נמצא", "error");
                }
            }
            Action::StartStageSingle(id) => {
                if let Some(song) = storage::get_song(&id) {
                    self.studio.player.pause();
                    self.studio.is_playing = false;
                    self.close_preview();
                    self.modal = ActiveModal::None;
                    self.stage.open = true;
                    self.stage.performance_name = song.title().to_string();
                    self.stage.songs = vec![song];
                    self.stage.song_index = 0;
                    self.load_stage_song_media(true);
                }
            }
            Action::SetSongBpm { song_id, bpm_text } => {
                let parsed = bpm_text
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v > 0.0);
                let _ = storage::set_bpm(&song_id, parsed);
                self.reload_library();
                self.show_toast("BPM עודכן", "success");
            }
            Action::OpenConfirmDelete(target) => {
                self.confirm_delete = Some(target);
                self.modal = ActiveModal::ConfirmDelete;
            }
            Action::ConfirmDelete => {
                if let Some(target) = self.confirm_delete.take() {
                    match target {
                        DeleteTarget::Song { id, title } => {
                            if storage::delete_song(&id) {
                                if self.studio.editing_id.as_deref() == Some(id.as_str()) {
                                    self.studio = StudioState::default();
                                }
                                self.reload_library();
                                self.reload_performances();
                                self.show_toast(format!("השיר \"{title}\" נמחק"), "info");
                            }
                        }
                        DeleteTarget::Performance { id, name } => {
                            if storage::delete_performance(&id) {
                                if self.setlist.editing_id.as_deref() == Some(id.as_str()) {
                                    self.setlist.editing_id = None;
                                    self.setlist.name.clear();
                                    self.setlist.date.clear();
                                    self.setlist.description.clear();
                                    self.setlist.song_ids.clear();
                                }
                                self.reload_performances();
                                self.show_toast(format!("ההופעה \"{name}\" נמחקה"), "info");
                            }
                        }
                    }
                }
                self.modal = ActiveModal::None;
            }

            // Studio fields & lyrics
            Action::StudioSetTitle(v) => {
                self.studio.title = v;
                self.refresh_studio_preview_bmp();
            }
            Action::StudioSetArtist(v) => {
                self.studio.artist = v;
                self.refresh_studio_preview_bmp();
            }
            Action::StudioSetLyrics(raw) => {
                self.studio.lyrics_text = raw.clone();
                let new_texts = split_lyrics_into_verses(&raw);
                self.studio.verses = reconcile_verses(&self.studio.verses, &new_texts);
                if let Some(sel) = self.studio.selected_verse {
                    if sel >= self.studio.verses.len() {
                        self.studio.selected_verse = None;
                    }
                }
                self.refresh_studio_preview_bmp();
            }
            Action::StudioSetTheme(t) => {
                self.studio.theme = t;
                self.refresh_studio_preview_bmp();
            }
            Action::StudioSetStageBrightness(b) => {
                self.studio.stage_brightness = b.clamp(0.3, 1.5);
                self.refresh_studio_preview_bmp();
            }
            Action::StudioSetAiBgPrompt(p) => {
                self.studio.ai_bg_prompt = p;
            }
            Action::StudioSetYoutubeUrl(u) => {
                self.studio.youtube_url = u;
            }
            Action::StudioOpenColorPicker(field) => {
                let current_hex = self.studio_color_for(field);
                let fallback = RgbColor::rgb(0x0f, 0x17, 0x2a);
                let color = RgbColor::from_hex(&current_hex, fallback);
                self.color_picker = ColorPickerModalState {
                    field,
                    hex: color.to_hex(),
                    color,
                };
                self.modal = ActiveModal::ColorPicker;
            }
            Action::StudioClearTextBg => {
                self.studio.text_bg_color.clear();
                self.refresh_studio_preview_bmp();
            }

            // Studio audio / mic / AI
            Action::StudioPickAudioFile => {
                if !self.interactive_dialogs {
                    return;
                }
                if let Some(path) = pick_audio_file() {
                    self.load_studio_audio_from_path(&path);
                }
            }
            Action::StudioDownloadYoutubeAudio => {
                let url = self.studio.youtube_url.trim().to_string();
                if url.is_empty() {
                    self.show_toast("יש להזין קישור יוטיוב", "error");
                    return;
                }
                self.start_youtube_audio_download(url, false);
            }
            Action::StudioOpenYoutubeSearch(target) => {
                self.youtube_search = YoutubeSearchModalState {
                    target,
                    extra_query: String::new(),
                    busy: false,
                    results: Vec::new(),
                    status: String::new(),
                };
                self.modal = ActiveModal::YoutubeSearch;
                if !self.studio.title.trim().is_empty() {
                    self.run_youtube_search();
                }
            }
            Action::StudioSelectMicDevice(dev) => {
                self.studio.selected_mic = dev;
            }
            Action::StudioToggleMicMonitor => {
                if self.studio.mic_monitoring {
                    self.studio.mic.stop();
                    self.studio.mic_monitoring = false;
                    self.studio.mic_recording = false;
                    self.studio.mic_level = 0.0;
                    self.studio.mic_label.clear();
                } else {
                    let dev = (!self.studio.selected_mic.is_empty())
                        .then_some(self.studio.selected_mic.as_str());
                    match self.studio.mic.start_monitor(dev) {
                        Ok(()) => {
                            self.studio.mic_monitoring = true;
                            self.show_toast("ניטור מיקרופון פעיל", "info");
                        }
                        Err(e) => self.show_toast(format!("שגיאת מיקרופון: {e}"), "error"),
                    }
                }
            }
            Action::StudioToggleMicRecord => {
                if self.studio.mic_recording {
                    match self.studio.mic.finish_recording() {
                        Ok((wav, dur)) => {
                            self.studio.mic_recording = false;
                            self.studio.mic_record_start = None;
                            self.studio.pending_audio = Some((wav.clone(), ".wav".into()));
                            if let Ok(loaded_dur) = self.studio.player.load_bytes(&wav, ".wav") {
                                self.studio.duration = loaded_dur.max(dur);
                                self.studio.cut = AudioCut::default();
                            }
                            self.show_toast(
                                format!("הקלטה נשמרה ({})", format_mm_ss(self.studio.duration)),
                                "success",
                            );
                            self.refresh_studio_preview_bmp();
                        }
                        Err(e) => {
                            self.studio.mic_recording = false;
                            self.show_toast(format!("שגיאת הקלטה: {e}"), "error");
                        }
                    }
                } else {
                    if !self.studio.mic_monitoring {
                        let dev = (!self.studio.selected_mic.is_empty())
                            .then_some(self.studio.selected_mic.as_str());
                        if let Err(e) = self.studio.mic.start_monitor(dev) {
                            self.show_toast(format!("שגיאת מיקרופון: {e}"), "error");
                            return;
                        }
                        self.studio.mic_monitoring = true;
                    }
                    self.studio.mic.begin_recording();
                    self.studio.mic_recording = true;
                    self.studio.mic_record_start = Some(Instant::now());
                    self.show_toast("הקלטה החלה...", "info");
                }
            }
            Action::StudioRunVocalRemoval => self.start_vocal_removal(),
            Action::StudioRunAiLyrics => self.start_ai_lyrics(),
            Action::StudioRunAiBackground => self.start_ai_background(),
            Action::StudioRunAutoTiming => self.start_auto_timing(),
            Action::StudioOpenTranscriptReview => {
                let transcript = self.studio.pending_transcript.clone().or_else(|| {
                    self.studio
                        .editing_id
                        .as_deref()
                        .and_then(storage::read_transcript)
                });
                let Some(tr) = transcript else {
                    self.show_toast("אין תמלול זמין — הפעל תזמון אוטומטי תחילה", "error");
                    return;
                };
                let entries = build_transcript_review(&self.studio.verses, &tr);
                self.transcript_review = TranscriptReviewModalState {
                    entries,
                    filter_changed_only: false,
                };
                self.modal = ActiveModal::TranscriptReview;
            }

            // Studio transport, timing & cut
            Action::StudioTogglePlay => {
                if self.studio.is_playing {
                    self.studio.player.pause();
                    self.studio.is_playing = false;
                } else {
                    if self.studio.duration <= 0.0 {
                        self.studio.duration = 60.0;
                        self.studio.player.set_silence_duration(60.0);
                    }
                    self.studio.player.play();
                    self.studio.is_playing = true;
                }
            }
            Action::StudioRewind => {
                let start = if self.studio.cut_enabled {
                    self.studio.cut.from
                } else {
                    0.0
                };
                self.studio.player.seek(start);
                self.studio.current_time = start;
                self.studio.active_verse = active_verse_index(&self.studio.verses, start);
                self.refresh_studio_preview_bmp();
            }
            Action::StudioSeek(t) => {
                let clamped = t.clamp(0.0, self.studio.duration.max(0.0));
                self.studio.player.seek(clamped);
                self.studio.current_time = clamped;
                self.studio.active_verse = active_verse_index(&self.studio.verses, clamped);
                self.refresh_studio_preview_bmp();
            }
            Action::StudioTapSync => {
                let Some(idx) = first_untimed_index(&self.studio.verses) else {
                    self.show_toast("כל הבתים כבר מתוזמנים", "info");
                    return;
                };
                let t = self.studio.current_time;
                if let Some(v) = self.studio.verses.get_mut(idx) {
                    move_verse_start(v, t);
                }
                self.studio.active_verse = active_verse_index(&self.studio.verses, t);
                self.refresh_studio_preview_bmp();
            }
            Action::StudioStampVerse(idx) => {
                let t = self.studio.current_time;
                if let Some(v) = self.studio.verses.get_mut(idx) {
                    move_verse_start(v, t);
                    self.studio.active_verse = active_verse_index(&self.studio.verses, t);
                    self.refresh_studio_preview_bmp();
                }
            }
            Action::StudioJumpToVerse(idx) => {
                if let Some(t) = self.studio.verses.get(idx).and_then(|v| v.start_time) {
                    self.studio.player.seek(t);
                    self.studio.current_time = t;
                    self.studio.active_verse = active_verse_index(&self.studio.verses, t);
                    self.refresh_studio_preview_bmp();
                }
            }
            Action::StudioNudgeVerse { verse_idx, delta } => {
                if let Some(v) = self.studio.verses.get_mut(verse_idx) {
                    let next = (v.start_time.unwrap_or(0.0) + delta).max(0.0);
                    move_verse_start(v, next);
                    self.refresh_studio_preview_bmp();
                }
            }
            Action::StudioClearVerseTiming(idx) => {
                if let Some(v) = self.studio.verses.get_mut(idx) {
                    v.start_time = None;
                    v.end_time = None;
                    v.lines = None;
                    self.refresh_studio_preview_bmp();
                }
            }
            Action::StudioSelectVerse(opt) => {
                self.studio.selected_verse = opt;
            }
            Action::StudioUpdateVerseText { verse_idx, text } => {
                if let Some(v) = self.studio.verses.get_mut(verse_idx) {
                    v.text = Some(text);
                    self.studio.lyrics_text = self
                        .studio
                        .verses
                        .iter()
                        .map(|vs| vs.text().to_string())
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    self.refresh_studio_preview_bmp();
                }
            }
            Action::StudioAddVerse => {
                self.studio.verses.push(Verse {
                    text: Some("בית חדש".into()),
                    ..Verse::default()
                });
                self.studio.lyrics_text = self
                    .studio
                    .verses
                    .iter()
                    .map(|vs| vs.text().to_string())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                self.refresh_studio_preview_bmp();
            }
            Action::StudioRemoveVerse(idx) => {
                if idx < self.studio.verses.len() {
                    self.studio.verses.remove(idx);
                    if self.studio.selected_verse == Some(idx) {
                        self.studio.selected_verse = None;
                    }
                    self.studio.lyrics_text = self
                        .studio
                        .verses
                        .iter()
                        .map(|vs| vs.text().to_string())
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    self.refresh_studio_preview_bmp();
                }
            }
            Action::StudioNudgeWord {
                verse_idx,
                word_idx,
                delta,
            } => {
                if let Some(v) = self.studio.verses.get_mut(verse_idx) {
                    let words = super::verses::flat_words(v);
                    if let Some(w) = words.get(word_idx) {
                        let next = (w.start_time + delta).max(0.0);
                        set_word_start(v, word_idx, next);
                        self.refresh_studio_preview_bmp();
                    }
                }
            }
            Action::StudioToggleCut => {
                self.studio.cut_enabled = !self.studio.cut_enabled;
                if self.studio.cut_enabled {
                    self.studio.cut = AudioCut::default();
                    self.studio
                        .player
                        .set_range(self.studio.cut.from, self.studio.cut.to);
                } else {
                    self.studio.player.set_range(0.0, None);
                }
            }
            Action::StudioSetCutFrom(v) => {
                if let Err(msg) = self.studio.cut.cut_start_at(v, self.studio.duration) {
                    self.show_toast(msg, "error");
                }
                if self.studio.cut_enabled {
                    self.studio
                        .player
                        .set_range(self.studio.cut.from, self.studio.cut.to);
                }
            }
            Action::StudioSetCutTo(v) => {
                if let Err(msg) = self.studio.cut.cut_end_at(v, self.studio.duration) {
                    self.show_toast(msg, "error");
                }
                if self.studio.cut_enabled {
                    self.studio
                        .player
                        .set_range(self.studio.cut.from, self.studio.cut.to);
                }
            }
            Action::StudioMarkCutFromNow => {
                if let Err(msg) = self
                    .studio
                    .cut
                    .cut_start_at(self.studio.current_time, self.studio.duration)
                {
                    self.show_toast(msg, "error");
                }
                if self.studio.cut_enabled {
                    self.studio
                        .player
                        .set_range(self.studio.cut.from, self.studio.cut.to);
                }
            }
            Action::StudioMarkCutToNow => {
                if let Err(msg) = self
                    .studio
                    .cut
                    .cut_end_at(self.studio.current_time, self.studio.duration)
                {
                    self.show_toast(msg, "error");
                }
                if self.studio.cut_enabled {
                    self.studio
                        .player
                        .set_range(self.studio.cut.from, self.studio.cut.to);
                }
            }
            Action::StudioApplyCut => self.apply_studio_audio_cut(),
            Action::StudioRestoreFullAudio => self.restore_studio_full_audio(),
            Action::StudioSave => self.save_studio_song(),

            // Setlist
            Action::SetlistNew => {
                self.setlist.editing_id = None;
                self.setlist.name = "הופעה חדשה".into();
                self.setlist.date.clear();
                self.setlist.description.clear();
                self.setlist.song_ids.clear();
                self.persist_current_setlist();
                self.show_toast("נוצרה הופעה חדשה", "success");
            }
            Action::SetlistSelect(id) => {
                if let Some(perf) = storage::get_performance(&id) {
                    self.load_performance_into_editor(&perf);
                }
            }
            Action::SetlistSetName(v) => {
                self.setlist.name = v;
                self.persist_current_setlist();
            }
            Action::SetlistSetDate(v) => {
                self.setlist.date = v;
                self.persist_current_setlist();
            }
            Action::SetlistSetDescription(v) => {
                self.setlist.description = v;
                self.persist_current_setlist();
            }
            Action::SetlistSetPickerSearch(q) => {
                self.setlist.picker_search = q;
            }
            Action::SetlistAddSong(id) => {
                self.setlist.song_ids.push(id);
                self.persist_current_setlist();
            }
            Action::SetlistRemoveSong(idx) => {
                if idx < self.setlist.song_ids.len() {
                    self.setlist.song_ids.remove(idx);
                    self.persist_current_setlist();
                }
            }
            Action::SetlistMoveSong { idx, delta } => {
                let len = self.setlist.song_ids.len();
                let new_idx = idx as isize + delta;
                if idx < len && new_idx >= 0 && (new_idx as usize) < len {
                    self.setlist.song_ids.swap(idx, new_idx as usize);
                    self.persist_current_setlist();
                }
            }
            Action::SetlistSortByBpm => {
                self.setlist.song_ids.sort_by(|a, b| {
                    let ba = self
                        .songs_by_id
                        .get(a)
                        .and_then(|s| match s.bpm {
                            Bpm::Value(v) => Some(v),
                            _ => None,
                        })
                        .unwrap_or(f64::INFINITY);
                    let bb = self
                        .songs_by_id
                        .get(b)
                        .and_then(|s| match s.bpm {
                            Bpm::Value(v) => Some(v),
                            _ => None,
                        })
                        .unwrap_or(f64::INFINITY);
                    ba.total_cmp(&bb)
                });
                self.persist_current_setlist();
                self.show_toast("רשימת השירים מוינה לפי קצב (BPM)", "success");
            }
            Action::StartStageSetlist => {
                let songs: Vec<Song> = self
                    .setlist
                    .song_ids
                    .iter()
                    .filter_map(|id| storage::get_song(id))
                    .collect();
                if songs.is_empty() {
                    self.show_toast("אין שירים ברשימת ההופעה", "error");
                    return;
                }
                self.studio.player.pause();
                self.studio.is_playing = false;
                self.close_preview();
                self.modal = ActiveModal::None;
                self.stage.open = true;
                self.stage.performance_name = if self.setlist.name.trim().is_empty() {
                    "הופעה".into()
                } else {
                    self.setlist.name.clone()
                };
                self.stage.songs = songs;
                self.stage.song_index = 0;
                self.load_stage_song_media(true);
            }

            // Live Stage
            Action::StageTogglePlay => {
                if self.stage.is_playing {
                    self.stage.player.pause();
                    self.stage.is_playing = false;
                } else {
                    self.stage.player.play();
                    self.stage.is_playing = true;
                }
            }
            Action::StageSeek(t) => {
                let clamped = t.clamp(0.0, self.stage.duration.max(0.0));
                self.stage.player.seek(clamped);
                self.stage.current_time = clamped;
                if self.stage.is_video_song && !self.stage.player.has_native_video() {
                    self.stage.video.set_time(clamped, true);
                }
                self.refresh_stage_frame();
            }
            Action::StageStepVerse(delta) => {
                if let Some(song) = self.stage.current_song().cloned() {
                    let timed: Vec<f64> = song.verses.iter().filter_map(|v| v.start_time).collect();
                    if !timed.is_empty() {
                        let cur =
                            active_verse_index(&song.verses, self.stage.current_time).unwrap_or(0);
                        let target_idx =
                            (cur as isize + delta).clamp(0, (timed.len() - 1) as isize) as usize;
                        let target_t = timed[target_idx];
                        self.dispatch(Action::StageSeek(target_t));
                    }
                }
            }
            Action::StageStepSong(delta) => {
                let len = self.stage.songs.len();
                if len == 0 {
                    return;
                }
                let next = self.stage.song_index as isize + delta;
                if next >= 0 && (next as usize) < len {
                    self.stage.song_index = next as usize;
                    self.load_stage_song_media(true);
                }
            }
            Action::StageExit => {
                self.stage.player.clear();
                self.stage.video.stop();
                self.stage.slide_renderer.clear();
                self.stage.open = false;
                self.stage.is_playing = false;
                self.stage.frame_bmp = None;
            }

            // Quick Preview
            Action::PreviewTogglePlay => {
                if self.preview.is_playing {
                    self.preview.player.pause();
                    self.preview.is_playing = false;
                } else {
                    self.preview.player.play();
                    self.preview.is_playing = true;
                }
            }
            Action::PreviewSeek(t) => {
                let clamped = t.clamp(0.0, self.preview.duration.max(0.0));
                self.preview.player.seek(clamped);
                self.preview.current_time = clamped;
                if self.preview.is_video_song && !self.preview.player.has_native_video() {
                    self.preview.video.set_time(clamped, true);
                }
                self.refresh_preview_frame();
            }
            Action::PreviewToFullscreen => self.promote_preview_to_stage(),

            // Modals: Video Import
            Action::OpenVideoImport => {
                self.video_import = VideoImportModalState {
                    mode_youtube: true,
                    ..VideoImportModalState::default()
                };
                self.modal = ActiveModal::VideoImport;
            }
            Action::VideoImportSetModeYoutube(yt) => {
                self.video_import.mode_youtube = yt;
            }
            Action::VideoImportSetYoutubeUrl(u) => {
                self.video_import.youtube_url = u;
            }
            Action::VideoImportPickLocalFile => {
                if !self.interactive_dialogs {
                    return;
                }
                if let Some(p) = pick_video_file() {
                    if self.video_import.title.trim().is_empty() {
                        if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                            self.video_import.title = stem.to_string();
                        }
                    }
                    self.video_import.local_path = Some(p);
                }
            }
            Action::VideoImportSetTitle(t) => self.video_import.title = t,
            Action::VideoImportSetArtist(a) => self.video_import.artist = a,
            Action::VideoImportSubmit => self.submit_video_import(),

            // Modals: CSV Import
            Action::OpenCsvImport => {
                self.csv_import = CsvImportModalState::default();
                self.modal = ActiveModal::CsvImport;
            }
            Action::CsvImportPickFile => {
                if !self.interactive_dialogs {
                    return;
                }
                if let Some(p) = pick_csv_file() {
                    match std::fs::read(&p)
                        .map_err(|e| e.to_string())
                        .and_then(|b| csv_import::parse(&b))
                    {
                        Ok(rows) => {
                            self.csv_import.parsed_count = rows.len();
                            self.csv_import.file_path = Some(p);
                        }
                        Err(e) => self.show_toast(format!("קובץ CSV לא תקין: {e}"), "error"),
                    }
                }
            }
            Action::CsvImportStart => self.start_csv_import(),

            // Modals: PPTX Export
            Action::OpenPptxExport(target) => {
                self.pptx_modal = PptxModalState {
                    target: Some(target),
                    ..PptxModalState::default()
                };
                self.modal = ActiveModal::PptxExport;
            }
            Action::PptxSetWaitForClick(v) => self.pptx_modal.wait_for_click = v,
            Action::PptxSetWordAnimation(v) => self.pptx_modal.word_animation = v,
            Action::PptxRunExport => self.run_pptx_export(),

            // Modals: Video Export
            Action::OpenVideoExport(target) => {
                self.video_export = VideoExportModalState {
                    target: Some(target),
                    ..VideoExportModalState::default()
                };
                self.modal = ActiveModal::VideoExport;
            }
            Action::VideoExportSetFps(fps) => {
                self.video_export.fps = fps.clamp(15.0, 60.0);
            }
            Action::VideoExportRun => self.run_video_export(),
            Action::RevealExport(path) => {
                if self.interactive_dialogs {
                    reveal_in_file_manager(&path);
                }
            }

            // Modals: YouTube Search
            Action::YoutubeSearchSetExtra(q) => self.youtube_search.extra_query = q,
            Action::YoutubeSearchRun => self.run_youtube_search(),
            Action::YoutubeSearchPick(idx) => {
                if let Some(pick) = self.youtube_search.results.get(idx).cloned() {
                    let for_singer = self.youtube_search.target == SearchTarget::Singer;
                    if !for_singer {
                        self.studio.youtube_url = pick.url.clone();
                    }
                    self.modal = ActiveModal::None;
                    self.start_youtube_audio_download(pick.url, for_singer);
                }
            }

            // Modals: Color Picker
            Action::ColorPickerSetRgb(rgb) => {
                self.color_picker.color = rgb;
                self.color_picker.hex = rgb.to_hex();
            }
            Action::ColorPickerSetHex(hex) => {
                self.color_picker.hex = hex.clone();
                if is_hex_color(hex.trim()) {
                    self.color_picker.color =
                        RgbColor::from_hex(hex.trim(), self.color_picker.color);
                }
            }
            Action::ColorPickerApply => {
                let hex = self.color_picker.color.to_hex();
                self.set_studio_color(self.color_picker.field, hex);
                self.modal = ActiveModal::None;
                self.refresh_studio_preview_bmp();
            }

            // Modals: Transcript Review
            Action::ReviewSetWordText { idx, text } => {
                if let Some(entry) = self.transcript_review.entries.get_mut(idx) {
                    entry.edited = text;
                }
            }
            Action::ReviewUseHeard(idx) => {
                if let Some(entry) = self.transcript_review.entries.get_mut(idx) {
                    if !entry.heard.is_empty() {
                        entry.edited = entry.heard.clone();
                    }
                }
            }
            Action::ReviewToggleChangedOnly => {
                self.transcript_review.filter_changed_only =
                    !self.transcript_review.filter_changed_only;
            }
            Action::ReviewApply => {
                apply_transcript_review(&mut self.studio.verses, &self.transcript_review.entries);
                self.studio.lyrics_text = self
                    .studio
                    .verses
                    .iter()
                    .map(|v| v.text().to_string())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                self.modal = ActiveModal::None;
                self.refresh_studio_preview_bmp();
                self.show_toast("תיקוני התמלול הוחלו על המילים", "success");
            }

            // Modals: Settings & Help
            Action::OpenSettings => self.modal = ActiveModal::Settings,
            Action::OpenShortcutsHelp => self.modal = ActiveModal::ShortcutsHelp,
        }
    }

    fn handle_key(&mut self, key: KeyAction) {
        if self.stage.open {
            match key {
                KeyAction::Space => self.dispatch(Action::StageTogglePlay),
                KeyAction::Left => {
                    let t = (self.stage.current_time - 5.0).max(0.0);
                    self.dispatch(Action::StageSeek(t));
                }
                KeyAction::Right => {
                    let t = (self.stage.current_time + 5.0).min(self.stage.duration);
                    self.dispatch(Action::StageSeek(t));
                }
                KeyAction::Up => self.dispatch(Action::StageStepVerse(-1)),
                KeyAction::Down => self.dispatch(Action::StageStepVerse(1)),
                KeyAction::PageUp => self.dispatch(Action::StageStepSong(-1)),
                KeyAction::PageDown => self.dispatch(Action::StageStepSong(1)),
                KeyAction::Escape => self.dispatch(Action::StageExit),
                KeyAction::Enter => {}
            }
            return;
        }
        if self.modal != ActiveModal::None {
            if key == KeyAction::Escape {
                self.dispatch(Action::CloseModal);
            } else if self.modal == ActiveModal::QuickPreview && key == KeyAction::Space {
                self.dispatch(Action::PreviewTogglePlay);
            }
        }
    }

    fn handle_tick(&mut self) {
        // 1. Drain background events
        let events: Vec<BgEvent> = self
            .inbox
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default();
        for ev in events {
            self.apply_bg_event(ev);
        }

        // 2. Expire toast
        if let Some(toast) = &self.toast {
            if Instant::now() >= toast.expires_at {
                self.toast = None;
            }
        }

        // 3. Poll update status lightly
        if !self.update_banner.dismissed {
            let st = update::status_json();
            let state = st
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let version = st
                .get("available_version")
                .and_then(Value::as_str)
                .map(String::from);
            if version.is_some() {
                self.update_banner.available_version = version;
                self.update_banner.state = state;
            }
        }

        // 3b. Poll CSV import completion
        if self.csv_import.busy {
            let finished = self
                .csv_import
                .progress
                .lock()
                .map(|p| p.done && !p.running)
                .unwrap_or(false);
            if finished {
                self.csv_import.busy = false;
                self.reload_library();
                self.show_toast("ייבוא CSV הסתיים", "success");
            }
        }

        // 4. Studio playback & mic
        if self.active_tab == Tab::Studio && !self.stage.open {
            let dur = self.studio.player.duration();
            if dur > 0.0 && (dur - self.studio.duration).abs() > 0.05 {
                self.studio.duration = dur;
                if !self.studio.cut_enabled {
                    self.studio.cut = AudioCut::default();
                }
            }
            if self.studio.is_playing {
                self.studio.current_time = self.studio.player.current_time();
                self.studio.is_playing = self.studio.player.is_playing();
                if self.studio.player.take_finished() {
                    self.studio.is_playing = false;
                }
                self.studio.active_verse =
                    active_verse_index(&self.studio.verses, self.studio.current_time);
                self.refresh_studio_preview_bmp();
            }
            if self.studio.mic_monitoring {
                let peak = self.studio.mic.current_level();
                self.studio.mic_level = peak;
                self.studio.mic_label = mic_level_label(peak).to_string();
            }
        }

        // 5. Quick preview playback
        if self.modal == ActiveModal::QuickPreview {
            let dur = self.preview.player.duration();
            if dur > 0.0 && (dur - self.preview.duration).abs() > 0.05 {
                self.preview.duration = dur;
            }
            if self.preview.is_playing {
                self.preview.current_time = self.preview.player.current_time();
                self.preview.is_playing = self.preview.player.is_playing();
                if self.preview.player.take_finished() {
                    self.preview.is_playing = false;
                }
            }
            self.refresh_preview_frame();
        }

        // 6. Fullscreen Live Stage playback + auto-advance
        if self.stage.open {
            let dur = self.stage.player.duration();
            if dur > 0.0 && (dur - self.stage.duration).abs() > 0.05 {
                self.stage.duration = dur;
            }
            if self.stage.is_playing {
                self.stage.current_time = self.stage.player.current_time();
                self.stage.is_playing = self.stage.player.is_playing();
                if self.stage.player.take_finished() {
                    if self.stage.song_index + 1 < self.stage.songs.len() {
                        self.stage.song_index += 1;
                        self.load_stage_song_media(true);
                    } else {
                        self.stage.is_playing = false;
                    }
                }
            }
            self.refresh_stage_frame();
        }
    }

    fn apply_bg_event(&mut self, event: BgEvent) {
        match event {
            BgEvent::StudioYoutubeAudio { result, for_singer } => {
                self.studio.busy_youtube = false;
                match result {
                    Ok((bytes, dur, yt_title, yt_artist)) => {
                        if for_singer {
                            self.studio.pending_singer = Some((bytes, ".mp3".into()));
                            self.show_toast("הקלטת זמר מיוטיוב נטענה בהצלחה", "success");
                        } else {
                            self.studio.pending_audio = Some((bytes.clone(), ".mp3".into()));
                            if let Ok(d) = self.studio.player.load_bytes(&bytes, ".mp3") {
                                self.studio.duration = d.max(dur);
                                self.studio.cut = AudioCut::default();
                            }
                            if self.studio.title.trim().is_empty() && !yt_title.is_empty() {
                                self.studio.title = yt_title;
                            }
                            if self.studio.artist.trim().is_empty() && !yt_artist.is_empty() {
                                self.studio.artist = yt_artist;
                            }
                            self.show_toast("אודיו מיוטיוב נטען בהצלחה", "success");
                            self.refresh_studio_preview_bmp();
                        }
                    }
                    Err(e) => self.show_toast(format!("שגיאה בהורדה מיוטיוב: {e}"), "error"),
                }
            }
            BgEvent::StudioAiLyrics(res) => {
                self.studio.busy_ai_lyrics = false;
                match res {
                    Ok(lyrics) => {
                        self.dispatch(Action::StudioSetLyrics(lyrics));
                        self.show_toast("מילות השיר נמצאו והועתקו לעורך", "success");
                    }
                    Err(e) => self.show_toast(format!("שגיאה בחיפוש מילים: {e}"), "error"),
                }
            }
            BgEvent::StudioAiBackground(res) => {
                self.studio.busy_ai_bg = false;
                match res {
                    Ok(png) => {
                        self.studio.pending_ai_bg_png = Some(png);
                        self.studio.theme = "ai".into();
                        self.studio.slide_renderer.clear();
                        self.refresh_studio_preview_bmp();
                        self.show_toast("רקע AI נוצר בהצלחה", "success");
                    }
                    Err(e) => self.show_toast(format!("שגיאה ביצירת רקע: {e}"), "error"),
                }
            }
            BgEvent::StudioAutoTiming(res) => {
                self.studio.busy_auto_timing = false;
                match res {
                    Ok(map) => {
                        apply_auto_timing_response(&mut self.studio.verses, &map);
                        if let Some(tr) = map.get("transcript").cloned() {
                            self.studio.pending_transcript = Some(tr);
                        }
                        self.refresh_studio_preview_bmp();
                        self.show_toast("תזמון אוטומטי הושלם בהצלחה", "success");
                    }
                    Err(e) => self.show_toast(format!("שגיאה בתזמון אוטומטי: {e}"), "error"),
                }
            }
            BgEvent::StudioVocalsProgress { status, fraction } => {
                self.studio.vocals_status = status;
                self.studio.vocals_progress = fraction;
            }
            BgEvent::StudioVocalsDone(res) => {
                self.studio.busy_vocals = false;
                self.studio.vocals_status.clear();
                self.studio.vocals_progress = 0.0;
                match res {
                    Ok((mp3, dur)) => {
                        // Preserve original audio as singer reference if none yet
                        if self.studio.pending_singer.is_none() && !self.studio.has_existing_singer
                        {
                            self.studio.pending_singer = self.studio.pending_audio.clone();
                        }
                        self.studio.pending_audio = Some((mp3.clone(), ".mp3".into()));
                        if let Ok(d) = self.studio.player.load_bytes(&mp3, ".mp3") {
                            self.studio.duration = d.max(dur);
                            self.studio.cut = AudioCut::default();
                        }
                        self.show_toast("הסרת שירה הושלמה!", "success");
                    }
                    Err(e) => self.show_toast(format!("שגיאה בהסרת שירה: {e}"), "error"),
                }
            }
            BgEvent::YoutubeSearchDone(res) => {
                self.youtube_search.busy = false;
                match res {
                    Ok(picks) => {
                        self.youtube_search.status = if picks.is_empty() {
                            "לא נמצאו תוצאות".into()
                        } else {
                            format!("נמצאו {} תוצאות", picks.len())
                        };
                        self.youtube_search.results = picks;
                    }
                    Err(e) => {
                        self.youtube_search.status = format!("שגיאה: {e}");
                        self.show_toast(format!("שגיאה בחיפוש יוטיוב: {e}"), "error");
                    }
                }
            }
            BgEvent::VideoImportDone(res) => {
                self.video_import.busy = false;
                match res {
                    Ok(song) => {
                        self.video_import.status.clear();
                        self.modal = ActiveModal::None;
                        self.reload_library();
                        self.show_toast(
                            format!("הוידאו \"{}\" יובא בהצלחה", song.title()),
                            "success",
                        );
                    }
                    Err(e) => {
                        self.video_import.status = e.clone();
                        self.show_toast(format!("שגיאה בייבוא וידאו: {e}"), "error");
                    }
                }
            }
            BgEvent::CsvImportDone => {
                self.csv_import.busy = false;
                self.reload_library();
                self.show_toast("ייבוא CSV הסתיים", "success");
            }
            BgEvent::PptxExportDone(res) => {
                self.pptx_modal.busy = false;
                match res {
                    Ok(path) => {
                        let final_path = if self.interactive_dialogs {
                            match save_export_with_dialog(&path) {
                                Ok(Some(saved)) => saved,
                                Ok(None) => path,
                                Err(_) => path,
                            }
                        } else {
                            path
                        };
                        self.pptx_modal.last_output = Some(final_path.clone());
                        self.pptx_modal.status = format!("המצגת נשמרה: {}", final_path.display());
                        self.show_toast("מצגת PowerPoint יוצאה בהצלחה", "success");
                    }
                    Err(e) => {
                        self.pptx_modal.status = format!("שגיאה: {e}");
                        self.show_toast(format!("שגיאה בייצוא מצגת: {e}"), "error");
                    }
                }
            }
            BgEvent::VideoExportDone(res) => {
                self.video_export.busy = false;
                match res {
                    Ok(path) => {
                        let final_path = if self.interactive_dialogs {
                            match save_export_with_dialog(&path) {
                                Ok(Some(saved)) => saved,
                                Ok(None) => path,
                                Err(_) => path,
                            }
                        } else {
                            path
                        };
                        self.video_export.last_output = Some(final_path.clone());
                        self.video_export.status =
                            format!("הווידאו נשמר: {}", final_path.display());
                        self.show_toast("קובץ MP4 יוצא בהצלחה", "success");
                    }
                    Err(e) => {
                        self.video_export.status = format!("שגיאה: {e}");
                        self.show_toast(format!("שגיאה בייצוא וידאו: {e}"), "error");
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Helper operations
    // -----------------------------------------------------------------------

    fn studio_color_for(&self, field: ColorField) -> String {
        match field {
            ColorField::Bg => self.studio.bg_color.clone(),
            ColorField::Text => self.studio.text_color.clone(),
            ColorField::Title => self.studio.title_color.clone(),
            ColorField::TextBg => self.studio.text_bg_color.clone(),
            ColorField::Glow => self.studio.glow_color.clone(),
            ColorField::Light => self.studio.light_color.clone(),
            ColorField::Highlight => self.studio.highlight_color.clone(),
        }
    }

    fn set_studio_color(&mut self, field: ColorField, hex: String) {
        match field {
            ColorField::Bg => self.studio.bg_color = hex,
            ColorField::Text => self.studio.text_color = hex,
            ColorField::Title => self.studio.title_color = hex,
            ColorField::TextBg => self.studio.text_bg_color = hex,
            ColorField::Glow => self.studio.glow_color = hex,
            ColorField::Light => self.studio.light_color = hex,
            ColorField::Highlight => self.studio.highlight_color = hex,
        }
    }

    pub fn load_studio_audio_from_path(&mut self, path: &Path) {
        match std::fs::read(path) {
            Ok(bytes) => {
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| format!(".{}", e.to_ascii_lowercase()))
                    .unwrap_or_else(|| ".mp3".into());
                self.studio.pending_audio = Some((bytes.clone(), ext.clone()));
                if let Ok(dur) = self.studio.player.load_bytes(&bytes, &ext) {
                    self.studio.duration = dur;
                    self.studio.cut = AudioCut::default();
                }
                if self.studio.title.trim().is_empty() {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        self.studio.title = stem.to_string();
                    }
                }
                self.show_toast("קובץ אודיו נטען", "success");
                self.refresh_studio_preview_bmp();
            }
            Err(e) => self.show_toast(format!("שגיאה בקריאת הקובץ: {e}"), "error"),
        }
    }

    fn apply_studio_audio_cut(&mut self) {
        if !self.studio.cut_enabled || self.studio.duration <= 0.0 {
            return;
        }
        let from = self.studio.cut.from;
        let to = self.studio.cut.effective_to(self.studio.duration);
        if (to - from) < 1.0 {
            self.show_toast("קטע החיתוך קצר מדי", "error");
            return;
        }
        let source_bytes = if let Some((bytes, ext)) = self.studio.pending_audio.clone() {
            Some((bytes, ext))
        } else if let Some(id) = self.studio.editing_id.as_deref() {
            storage::get_song(id)
                .and_then(|s| song_audio_disk_path(&s))
                .and_then(|p| {
                    let ext = p
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| format!(".{e}"))
                        .unwrap_or_else(|| ".mp3".into());
                    std::fs::read(&p).ok().map(|b| (b, ext))
                })
        } else {
            None
        };

        let Some((bytes, ext)) = source_bytes else {
            self.show_toast("אין אודיו לחיתוך", "error");
            return;
        };

        let mut tmp = match tempfile::Builder::new().suffix(&ext).tempfile() {
            Ok(t) => t,
            Err(e) => {
                self.show_toast(format!("שגיאה בקובץ זמני: {e}"), "error");
                return;
            }
        };
        if std::io::Write::write_all(&mut tmp, &bytes).is_err() {
            return;
        }
        match audio::decode(tmp.path())
            .ok()
            .and_then(|pcm| audio::trim_pcm(&pcm, from, Some(to)))
            .and_then(|trimmed| audio::encode_mp3(&trimmed, 192).ok())
        {
            Some(mp3) => {
                if let Some(id) = self.studio.editing_id.as_deref() {
                    if !self.studio.has_existing_full_audio {
                        let _ = storage::set_full_audio(id, Some((&bytes, &ext)));
                        self.studio.has_existing_full_audio = true;
                    }
                    let _ = storage::shift_transcript(id, -from);
                }
                for v in &mut self.studio.verses {
                    if let Some(st) = v.start_time {
                        move_verse_start(v, (st - from).max(0.0));
                    }
                }
                self.studio.pending_audio = Some((mp3.clone(), ".mp3".into()));
                if let Ok(d) = self.studio.player.load_bytes(&mp3, ".mp3") {
                    self.studio.duration = d;
                    self.studio.current_time = 0.0;
                    self.studio.cut_enabled = false;
                    self.studio.cut = AudioCut::default();
                    self.studio.player.set_range(0.0, None);
                }
                self.refresh_studio_preview_bmp();
                self.show_toast("חיתוך האודיו הוחל בהצלחה", "success");
            }
            None => self.show_toast("שגיאה בחיתוך האודיו", "error"),
        }
    }

    fn restore_studio_full_audio(&mut self) {
        let Some(id) = self.studio.editing_id.clone() else {
            return;
        };
        if let Some((bytes, ext)) = storage::full_audio(&id) {
            self.studio.pending_audio = Some((bytes.clone(), ext.clone()));
            if let Ok(d) = self.studio.player.load_bytes(&bytes, &ext) {
                self.studio.duration = d;
                self.studio.cut = AudioCut::default();
            }
            self.show_toast("האודיו המלא שוחזר", "success");
        } else {
            self.show_toast("לא נשמר אודיו מלא לשחזור", "error");
        }
    }

    fn save_studio_song(&mut self) {
        if self.studio.title.trim().is_empty() {
            self.show_toast("יש להזין שם שיר לפני השמירה", "error");
            return;
        }
        let mut song = self.studio.build_song_snapshot();
        if let Some(existing_id) = &self.studio.editing_id {
            if let Some(prev) = storage::get_song(existing_id) {
                song.bpm = prev.bpm;
                song.source = prev.source;
                song.has_video = prev.has_video;
                song.audio_filename = prev.audio_filename;
            }
        }
        let audio_arg = self
            .studio
            .pending_audio
            .as_ref()
            .map(|(b, ext)| (b.as_slice(), ext.as_str()));
        let singer_arg = self
            .studio
            .pending_singer
            .as_ref()
            .map(|(b, ext)| (b.as_slice(), ext.as_str()));

        match storage::save_song(song, audio_arg, singer_arg) {
            Ok(saved) => {
                if let Some(png) = self.studio.pending_ai_bg_png.take() {
                    let _ = storage::save_background(&saved.id, &png);
                    self.studio.has_existing_bg = true;
                }
                if let Some(tr) = self.studio.pending_transcript.take() {
                    let _ = storage::save_transcript(&saved.id, &tr);
                }
                self.studio.editing_id = Some(saved.id.clone());
                self.studio.has_existing_audio = saved.has_audio.unwrap_or(false);
                self.studio.has_existing_singer = saved.has_singer.unwrap_or(false);
                self.studio.pending_audio = None;
                self.studio.pending_singer = None;
                bpm::enqueue(&saved.id);
                self.reload_library();
                self.show_toast(format!("השיר \"{}\" נשמר בהצלחה", saved.title()), "success");
            }
            Err(e) => self.show_toast(format!("שגיאה בשמירת השיר: {e}"), "error"),
        }
    }

    fn start_youtube_audio_download(&mut self, url: String, for_singer: bool) {
        if self.studio.busy_youtube {
            return;
        }
        self.studio.busy_youtube = true;
        let inbox = Arc::clone(&self.inbox);
        let rt = self.rt.clone();
        std::thread::spawn(move || {
            let res = rt
                .block_on(youtube::download_audio_mp3(&url))
                .map(|(bytes, info)| (bytes, info.duration, info.title, info.artist))
                .map_err(|e| e.0);
            push_event(
                &inbox,
                BgEvent::StudioYoutubeAudio {
                    result: res,
                    for_singer,
                },
            );
        });
    }

    fn start_ai_lyrics(&mut self) {
        if self.studio.busy_ai_lyrics {
            return;
        }
        let title = self.studio.title.trim().to_string();
        let artist = self.studio.artist.trim().to_string();
        if title.is_empty() {
            self.show_toast("יש להזין שם שיר לחיפוש מילים", "error");
            return;
        }
        self.studio.busy_ai_lyrics = true;
        let inbox = Arc::clone(&self.inbox);
        let rt = self.rt.clone();
        std::thread::spawn(move || {
            let res = rt
                .block_on(gemini_lyrics::find_lyrics(&title, &artist))
                .and_then(|map| {
                    map.get("lyrics")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .ok_or_else(|| crate::gemini::GeminiError("לא נמצאו מילים".into()))
                })
                .map_err(|e| e.to_string());
            push_event(&inbox, BgEvent::StudioAiLyrics(res));
        });
    }

    fn start_ai_background(&mut self) {
        if self.studio.busy_ai_bg {
            return;
        }
        let title = self.studio.title.trim().to_string();
        let artist = self.studio.artist.trim().to_string();
        let lyrics = self.studio.lyrics_text.clone();
        let extra = self.studio.ai_bg_prompt.clone();
        let text_color = self.studio.text_color.clone();
        self.studio.busy_ai_bg = true;
        let inbox = Arc::clone(&self.inbox);
        let rt = self.rt.clone();
        std::thread::spawn(move || {
            let res = rt
                .block_on(gemini_background::generate_background(
                    &title,
                    &artist,
                    &lyrics,
                    &extra,
                    &text_color,
                ))
                .map_err(|e| e.to_string())
                .and_then(|map| {
                    let b64 = map
                        .get("image")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "לא התקבלה תמונה".to_string())?;
                    base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .map_err(|e| e.to_string())
                });
            push_event(&inbox, BgEvent::StudioAiBackground(res));
        });
    }

    fn start_auto_timing(&mut self) {
        if self.studio.busy_auto_timing {
            return;
        }
        let verses: Vec<String> = self
            .studio
            .verses
            .iter()
            .map(|v| v.text().to_string())
            .collect();
        if verses.is_empty() {
            self.show_toast("יש להזין מילים לפני תזמון אוטומטי", "error");
            return;
        }

        // Write available audio / singer audio to temp files or use disk files
        let editing_id = self.studio.editing_id.clone();
        let pending_singer = self.studio.pending_singer.clone();
        let pending_audio = self.studio.pending_audio.clone();
        let window = self.studio.cut_enabled.then_some((
            self.studio.cut.from,
            self.studio.cut.effective_to(self.studio.duration),
        ));

        self.studio.busy_auto_timing = true;
        let inbox = Arc::clone(&self.inbox);
        let rt = self.rt.clone();
        std::thread::spawn(move || {
            let res = (|| -> Result<Map<String, Value>, String> {
                let mut _tmp_singer = None;
                let mut _tmp_karaoke = None;

                let karaoke_path: Option<PathBuf> = if let Some((b, ext)) = pending_audio {
                    let mut f = tempfile::Builder::new()
                        .suffix(&ext)
                        .tempfile()
                        .map_err(|e| e.to_string())?;
                    std::io::Write::write_all(&mut f, &b).map_err(|e| e.to_string())?;
                    let p = f.path().to_path_buf();
                    _tmp_karaoke = Some(f);
                    Some(p)
                } else {
                    editing_id
                        .as_deref()
                        .and_then(storage::get_song)
                        .and_then(|s| song_audio_disk_path(&s))
                };

                let singer_path: Option<PathBuf> = if let Some((b, ext)) = pending_singer {
                    let mut f = tempfile::Builder::new()
                        .suffix(&ext)
                        .tempfile()
                        .map_err(|e| e.to_string())?;
                    std::io::Write::write_all(&mut f, &b).map_err(|e| e.to_string())?;
                    let p = f.path().to_path_buf();
                    _tmp_singer = Some(f);
                    Some(p)
                } else {
                    editing_id
                        .as_deref()
                        .and_then(song_singer_disk_path)
                        .or_else(|| karaoke_path.clone())
                };

                let Some(sp) = singer_path else {
                    return Err("יש לטעון קובץ אודיו לפני תזמון אוטומטי".into());
                };
                rt.block_on(auto_timing::time_song(
                    &sp,
                    karaoke_path.as_deref(),
                    &verses,
                    window,
                    None,
                ))
            })();
            push_event(&inbox, BgEvent::StudioAutoTiming(res));
        });
    }

    fn start_vocal_removal(&mut self) {
        if self.studio.busy_vocals {
            return;
        }
        let source = self.studio.pending_audio.clone().or_else(|| {
            self.studio
                .editing_id
                .as_deref()
                .and_then(storage::get_song)
                .and_then(|s| song_audio_disk_path(&s))
                .and_then(|p| {
                    let ext = p
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| format!(".{e}"))
                        .unwrap_or_else(|| ".mp3".into());
                    std::fs::read(&p).ok().map(|b| (b, ext))
                })
        });
        let Some((bytes, ext)) = source else {
            self.show_toast("יש לטעון אודיו לפני הסרת שירה", "error");
            return;
        };
        self.studio.busy_vocals = true;
        self.studio.vocals_status = "מכין מודל להסרת שירה...".into();
        self.studio.vocals_progress = 0.05;
        let inbox = Arc::clone(&self.inbox);
        let rt = self.rt.clone();
        std::thread::spawn(move || {
            let res = (|| -> Result<(Vec<u8>, f64), String> {
                let inbox_cb = Arc::clone(&inbox);
                let ready = rt.block_on(vocals::ensure_ready(&|msg, frac| {
                    push_event(
                        &inbox_cb,
                        BgEvent::StudioVocalsProgress {
                            status: msg.to_string(),
                            fraction: frac.unwrap_or(0.5) * 0.4,
                        },
                    );
                }))?;
                let mut tmp = tempfile::Builder::new()
                    .suffix(&ext)
                    .tempfile()
                    .map_err(|e| e.to_string())?;
                std::io::Write::write_all(&mut tmp, &bytes).map_err(|e| e.to_string())?;
                let pcm = audio::decode(tmp.path())?;
                let dur = pcm.frames() as f64 / pcm.rate.max(1) as f64;
                let inbox_cb2 = Arc::clone(&inbox);
                let inst = vocals::remove_vocals(&ready, &pcm, &mut |done, total| {
                    let frac = if total > 0 {
                        0.4 + 0.55 * (done as f64 / total as f64)
                    } else {
                        0.5
                    };
                    push_event(
                        &inbox_cb2,
                        BgEvent::StudioVocalsProgress {
                            status: format!("מסיר שירה... {done}/{total}"),
                            fraction: frac,
                        },
                    );
                })?;
                let mp3 = audio::encode_mp3(&inst, 192)?;
                Ok((mp3, dur))
            })();
            push_event(&inbox, BgEvent::StudioVocalsDone(res));
        });
    }

    fn run_youtube_search(&mut self) {
        if self.youtube_search.busy {
            return;
        }
        let title = self.studio.title.trim().to_string();
        let artist = self.studio.artist.trim().to_string();
        let extra = self.youtube_search.extra_query.trim().to_string();
        if title.is_empty() && extra.is_empty() {
            self.youtube_search.status = "יש להזין שם שיר או מילת חיפוש".into();
            return;
        }
        let target = self.youtube_search.target;
        self.youtube_search.busy = true;
        self.youtube_search.status = "מחפש ביוטיוב...".into();
        let inbox = Arc::clone(&self.inbox);
        let rt = self.rt.clone();
        std::thread::spawn(move || {
            let res = rt
                .block_on(async {
                    match target {
                        SearchTarget::Karaoke => {
                            karaoke_search::find_karaoke(&title, &artist, &extra).await
                        }
                        SearchTarget::Singer => {
                            karaoke_search::find_singer(&title, &artist, &extra).await
                        }
                    }
                })
                .map(|m| parse_search_results(&m))
                .map_err(|e| e.to_string());
            push_event(&inbox, BgEvent::YoutubeSearchDone(res));
        });
    }

    fn submit_video_import(&mut self) {
        if self.video_import.busy {
            return;
        }
        let title = self.video_import.title.trim().to_string();
        let artist = self.video_import.artist.trim().to_string();
        if self.video_import.mode_youtube {
            let url = self.video_import.youtube_url.trim().to_string();
            if url.is_empty() {
                self.video_import.status = "יש להזין קישור יוטיוב".into();
                return;
            }
            self.video_import.busy = true;
            self.video_import.status = "מוריד וידאו מיוטיוב...".into();
            let inbox = Arc::clone(&self.inbox);
            let rt = self.rt.clone();
            std::thread::spawn(move || {
                let res = rt.block_on(import_youtube_video(&url, &title, &artist));
                push_event(&inbox, BgEvent::VideoImportDone(res.map(Box::new)));
            });
        } else {
            let Some(path) = self.video_import.local_path.clone() else {
                self.video_import.status = "יש לבחור קובץ וידאו".into();
                return;
            };
            self.video_import.busy = true;
            self.video_import.status = "מייבא קובץ וידאו...".into();
            let inbox = Arc::clone(&self.inbox);
            std::thread::spawn(move || {
                let res = import_local_video(&path, &title, &artist);
                push_event(&inbox, BgEvent::VideoImportDone(res.map(Box::new)));
            });
        }
    }

    fn start_csv_import(&mut self) {
        if self.csv_import.busy {
            return;
        }
        let Some(path) = self.csv_import.file_path.clone() else {
            self.show_toast("יש לבחור קובץ CSV תחילה", "error");
            return;
        };
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                self.show_toast(format!("שגיאה בקריאת CSV: {e}"), "error");
                return;
            }
        };
        let rows = match csv_import::parse(&bytes) {
            Ok(r) => r,
            Err(e) => {
                self.show_toast(format!("CSV לא תקין: {e}"), "error");
                return;
            }
        };
        self.csv_import.busy = true;
        self.csv_import.cancel.store(false, Ordering::Relaxed);
        let progress = Arc::clone(&self.csv_import.progress);
        let cancel = Arc::clone(&self.csv_import.cancel);
        let rt = self.rt.clone();
        run_csv_import_job(rows, progress, cancel, rt);
    }

    fn run_pptx_export(&mut self) {
        if self.pptx_modal.busy {
            return;
        }
        let Some(target) = self.pptx_modal.target.clone() else {
            return;
        };
        let (songs, title, prefix) = match resolve_export_target(&target) {
            Ok(v) => v,
            Err(e) => {
                self.pptx_modal.status = e.clone();
                self.show_toast(e, "error");
                return;
            }
        };
        let wait_for_click = self.pptx_modal.wait_for_click;
        let word_animation = self.pptx_modal.word_animation;
        self.pptx_modal.busy = true;
        self.pptx_modal.status = "מייצא מצגת PowerPoint...".into();
        let inbox = Arc::clone(&self.inbox);
        std::thread::spawn(move || {
            let res = pptx::generate_presentation(
                &songs,
                &title,
                &prefix,
                None,
                wait_for_click,
                word_animation,
            );
            push_event(&inbox, BgEvent::PptxExportDone(res));
        });
    }

    fn run_video_export(&mut self) {
        if self.video_export.busy {
            return;
        }
        let Some(target) = self.video_export.target.clone() else {
            return;
        };
        let (songs, _title, prefix) = match resolve_export_target(&target) {
            Ok(v) => v,
            Err(e) => {
                self.video_export.status = e.clone();
                self.show_toast(e, "error");
                return;
            }
        };
        let fps = self.video_export.fps;
        let progress = video::Progress::default();
        self.video_export.progress = progress.clone();
        self.video_export.busy = true;
        self.video_export.status = "מרנדר קובץ וידאו MP4...".into();
        let inbox = Arc::clone(&self.inbox);
        std::thread::spawn(move || {
            let res = match target {
                ExportTarget::Song(_) => {
                    video::generate_karaoke_video(&songs[0], &prefix, None, fps, Some(progress))
                }
                ExportTarget::Performance(_) => {
                    video::generate_performance_video(&songs, &prefix, None, fps, Some(progress))
                }
            };
            push_event(&inbox, BgEvent::VideoExportDone(res));
        });
    }

    pub fn video_export_fraction(&self) -> f64 {
        (self.video_export.progress.load(Ordering::Relaxed) as f64 / 1000.0).clamp(0.0, 1.0)
    }

    pub fn setlist_total_duration(&self) -> f64 {
        self.setlist
            .song_ids
            .iter()
            .filter_map(|id| self.songs_by_id.get(id))
            .filter_map(|s| s.duration)
            .sum()
    }

    pub fn api_key_configured(&self) -> bool {
        config::api_key(&["GEMINI_API_KEY", "GOOGLE_API_KEY"]).is_some()
    }
}

fn push_event(inbox: &Arc<Mutex<Vec<BgEvent>>>, ev: BgEvent) {
    if let Ok(mut guard) = inbox.lock() {
        guard.push(ev);
    }
}

fn resolve_export_target(target: &ExportTarget) -> Result<(Vec<Song>, String, String), String> {
    match target {
        ExportTarget::Song(id) => {
            let song = storage::get_song(id).ok_or_else(|| "השיר לא נמצא".to_string())?;
            let title = song.title().to_string();
            let prefix = storage::slugify(&title);
            Ok((vec![song], title, prefix))
        }
        ExportTarget::Performance(id) => {
            let perf = storage::get_performance(id).ok_or_else(|| "ההופעה לא נמצאה".to_string())?;
            let songs = storage::performance_songs(&perf);
            if songs.is_empty() {
                return Err("אין שירים ברשימת ההופעה".into());
            }
            let name = perf
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("הופעה")
                .to_string();
            let prefix = storage::slugify(&name);
            Ok((songs, name, prefix))
        }
    }
}

pub fn song_audio_disk_path(song: &Song) -> Option<PathBuf> {
    if let Some(name) = &song.audio_filename {
        let p = config::paths().songs.join(&song.id).join(name);
        if p.exists() {
            return Some(p);
        }
    }
    let dir = config::paths().songs.join(&song.id);
    for ext in ["mp3", "wav", "m4a", "ogg", "flac"] {
        let p = dir.join(format!("audio.{ext}"));
        if p.exists() {
            return Some(p);
        }
    }
    None
}

fn song_singer_disk_path(song_id: &str) -> Option<PathBuf> {
    let dir = config::paths().songs.join(song_id);
    for ext in ["mp3", "wav", "m4a", "ogg", "flac"] {
        let p = dir.join(format!("singer.{ext}"));
        if p.exists() {
            return Some(p);
        }
    }
    None
}
