//! Comprehensive UI & state-machine integration tests for `reactor_ui`.
//!
//! Exercises every screen, modal, playback workflow, live karaoke slide rendering,
//! audio cut, transcript review, setlist management, and real PPTX export through
//! `AppModel::dispatch` against isolated temporary data directories.

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde_json::json;

use crate::song::{Bpm, Line, Song, Verse, Word};
use crate::{config, storage};

use super::audio_player::encode_wav_mono;
use super::media_bmp::StageSlideRenderer;
use super::palette::{Palette, RgbColor};
use super::state::{
    Action, ActiveModal, AppModel, ColorField, DeleteTarget, ExportTarget, KeyAction, SearchTarget,
    Tab,
};

/// Serializes tests that mutate the global `config::paths()` data directory.
fn test_env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct TestHarness {
    _guard: std::sync::MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
    _rt: tokio::runtime::Runtime,
    model: AppModel,
}

impl TestHarness {
    fn new() -> Self {
        let guard = test_env_lock().lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().expect("tempdir");
        config::init(dir.path().to_path_buf());
        config::ensure_dirs();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("rt");
        let model = AppModel::new(rt.handle().clone(), false);
        Self {
            _guard: guard,
            _dir: dir,
            _rt: rt,
            model,
        }
    }

    fn seed_song(&mut self, title: &str, artist: &str, bpm: Option<f64>) -> Song {
        let wav = encode_wav_mono(&vec![0.05f32; 44_100 * 12], 44_100);
        let song = Song {
            title: Some(title.into()),
            artist: Some(artist.into()),
            duration: Some(12.0),
            bpm: bpm.map(Bpm::Value).unwrap_or(Bpm::NotDetected),
            theme: Some("aurora".into()),
            verses: vec![
                Verse {
                    text: Some("שלום עולם יפה".into()),
                    start_time: Some(1.0),
                    end_time: Some(5.0),
                    lines: Some(vec![Line {
                        text: Some("שלום עולם יפה".into()),
                        start_time: Some(1.0),
                        end_time: Some(5.0),
                        words: Some(vec![
                            Word {
                                text: Some("שלום".into()),
                                start_time: Some(1.0),
                                end_time: Some(2.2),
                                ..Word::default()
                            },
                            Word {
                                text: Some("עולם".into()),
                                start_time: Some(2.3),
                                end_time: Some(3.6),
                                ..Word::default()
                            },
                            Word {
                                text: Some("יפה".into()),
                                start_time: Some(3.7),
                                end_time: Some(5.0),
                                ..Word::default()
                            },
                        ]),
                        ..Line::default()
                    }]),
                    ..Verse::default()
                },
                Verse {
                    text: Some("בית שני בשיר".into()),
                    start_time: Some(6.0),
                    end_time: Some(10.0),
                    ..Verse::default()
                },
            ],
            ..Song::default()
        };
        let saved = storage::save_song(song, Some((&wav, ".wav")), None).expect("save song");
        self.model.reload_library();
        saved
    }
}

#[test]
fn palette_matches_css_tokens_across_all_three_themes() {
    let orig = Palette::for_theme("original");
    assert!(!orig.is_light);
    assert_eq!(orig.bg.to_hex(), "#0b0f19");
    assert_eq!(orig.surface.to_hex(), "#111827");
    assert_eq!(orig.primary.to_hex(), "#38bdf8");
    assert_eq!(orig.gold.to_hex(), "#f59e0b");

    let dark = Palette::for_theme("dark");
    assert!(!dark.is_light);
    assert_eq!(dark.bg.to_hex(), "#161616");
    assert_eq!(dark.surface.to_hex(), "#222222");
    assert_eq!(dark.primary.to_hex(), "#ffffff");

    let light = Palette::for_theme("light");
    assert!(light.is_light);
    assert_eq!(light.bg.to_hex(), "#f7f7f8");
    assert_eq!(light.surface.to_hex(), "#ffffff");
    assert_eq!(light.primary.to_hex(), "#18181b");
}

#[test]
fn theme_switch_updates_model_and_persists_setting() {
    let mut h = TestHarness::new();
    h.model.dispatch(Action::SetThemeMode("light".into()));
    assert_eq!(h.model.theme_mode, "light");
    assert!(h.model.palette().is_light);
    assert_eq!(crate::ui_settings::theme(), "light");

    h.model.dispatch(Action::SetThemeMode("dark".into()));
    assert_eq!(h.model.theme_mode, "dark");
    assert_eq!(crate::ui_settings::theme(), "dark");

    h.model.dispatch(Action::SetThemeMode("original".into()));
    assert_eq!(h.model.theme_mode, "original");
    assert_eq!(crate::ui_settings::theme(), "original");
}

#[test]
fn library_search_bpm_and_delete_confirmation_flow() {
    let mut h = TestHarness::new();
    let s1 = h.seed_song("ירושלים של זהב", "נעמי שמר", Some(82.0));
    let s2 = h.seed_song("הללויה", "גלי עטרי", Some(110.0));
    assert_eq!(h.model.songs.len(), 2);

    h.model.dispatch(Action::SetLibrarySearch("ירושלים".into()));
    assert_eq!(h.model.songs.len(), 1);
    assert_eq!(h.model.songs[0].id, s1.id);

    h.model.dispatch(Action::SetLibrarySearch(String::new()));
    assert_eq!(h.model.songs.len(), 2);

    h.model.dispatch(Action::SetSongBpm {
        song_id: s2.id.clone(),
        bpm_text: "124".into(),
    });
    let updated = storage::get_song(&s2.id).unwrap();
    assert_eq!(updated.bpm, Bpm::Value(124.0));

    // Delete via confirmation modal
    h.model
        .dispatch(Action::OpenConfirmDelete(DeleteTarget::Song {
            id: s1.id.clone(),
            title: s1.title().to_string(),
        }));
    assert_eq!(h.model.modal, ActiveModal::ConfirmDelete);
    h.model.dispatch(Action::ConfirmDelete);
    assert_eq!(h.model.modal, ActiveModal::None);
    assert_eq!(h.model.songs.len(), 1);
    assert!(storage::get_song(&s1.id).is_none());
}

#[test]
fn studio_create_reconcile_tap_sync_nudge_and_save() {
    let mut h = TestHarness::new();
    h.model.dispatch(Action::NewSong);
    assert_eq!(h.model.active_tab, Tab::Studio);

    h.model
        .dispatch(Action::StudioSetTitle("שיר חדש לבדיקה".into()));
    h.model
        .dispatch(Action::StudioSetArtist("אמן לדוגמה".into()));
    h.model.dispatch(Action::StudioSetLyrics(
        "בית ראשון\nשורה שנייה\n\nבית שני".into(),
    ));
    assert_eq!(h.model.studio.verses.len(), 2);

    // Seek and tap-sync both verses
    h.model.studio.duration = 30.0;
    h.model.dispatch(Action::StudioSeek(3.5));
    h.model.dispatch(Action::StudioTapSync);
    assert_eq!(h.model.studio.verses[0].start_time, Some(3.5));

    h.model.dispatch(Action::StudioSeek(12.0));
    h.model.dispatch(Action::StudioTapSync);
    assert_eq!(h.model.studio.verses[1].start_time, Some(12.0));

    // Nudge verse 0 by +0.5s
    h.model.dispatch(Action::StudioNudgeVerse {
        verse_idx: 0,
        delta: 0.5,
    });
    assert!((h.model.studio.verses[0].start_time.unwrap() - 4.0).abs() < 1e-6);

    // Edit lyrics slightly — reconcile_verses must preserve timestamps
    h.model.dispatch(Action::StudioSetLyrics(
        "בית ראשון\nשורה שנייה!\n\nבית שני".into(),
    ));
    assert_eq!(h.model.studio.verses.len(), 2);
    assert!((h.model.studio.verses[0].start_time.unwrap() - 4.0).abs() < 1e-6);
    assert!((h.model.studio.verses[1].start_time.unwrap() - 12.0).abs() < 1e-6);

    // Save to disk and verify reload
    h.model.dispatch(Action::StudioSave);
    let saved_id = h.model.studio.editing_id.clone().expect("saved id");
    let loaded = storage::get_song(&saved_id).expect("loaded song");
    assert_eq!(loaded.title(), "שיר חדש לבדיקה");
    assert_eq!(loaded.artist(), "אמן לדוגמה");
    assert_eq!(loaded.verses.len(), 2);
}

#[test]
fn studio_word_level_nudge_and_color_picker_modal() {
    let mut h = TestHarness::new();
    let s = h.seed_song("שיר מילים", "זמר", Some(100.0));
    h.model.dispatch(Action::EditSong(s.id.clone()));
    assert_eq!(h.model.active_tab, Tab::Studio);

    h.model.dispatch(Action::StudioSelectVerse(Some(0)));
    h.model.dispatch(Action::StudioNudgeWord {
        verse_idx: 0,
        word_idx: 1,
        delta: 0.3,
    });
    let words = super::verses::flat_words(&h.model.studio.verses[0]);
    assert!((words[1].start_time - 2.6).abs() < 1e-6);

    // Color picker modal updates highlight color and live preview BMP
    h.model
        .dispatch(Action::StudioOpenColorPicker(ColorField::Highlight));
    assert_eq!(h.model.modal, ActiveModal::ColorPicker);
    h.model
        .dispatch(Action::ColorPickerSetRgb(RgbColor::rgb(0x34, 0xd3, 0x99)));
    assert_eq!(h.model.color_picker.hex, "#34d399");
    h.model.dispatch(Action::ColorPickerApply);
    assert_eq!(h.model.modal, ActiveModal::None);
    assert_eq!(h.model.studio.highlight_color, "#34d399");
    assert!(h.model.studio.preview_bmp.is_some());
}

#[test]
fn studio_audio_cut_trims_audio_shifts_verses_and_restores() {
    let mut h = TestHarness::new();
    let s = h.seed_song("שיר לחיתוך", "אמן", None);
    h.model.dispatch(Action::EditSong(s.id.clone()));
    h.model.studio.duration = 12.0;

    h.model.dispatch(Action::StudioToggleCut);
    assert!(h.model.studio.cut_enabled);
    h.model.dispatch(Action::StudioSetCutFrom(2.0));
    h.model.dispatch(Action::StudioSetCutTo(10.0));
    h.model.dispatch(Action::StudioApplyCut);

    assert!(!h.model.studio.cut_enabled);
    assert!(h.model.studio.has_existing_full_audio);
    // Verse 1 started at 6.0 -> shifted by -2.0 to 4.0
    assert!((h.model.studio.verses[1].start_time.unwrap() - 4.0).abs() < 0.05);
    assert!((h.model.studio.duration - 8.0).abs() < 0.5);

    h.model.dispatch(Action::StudioRestoreFullAudio);
    assert!((h.model.studio.duration - 12.0).abs() < 0.5);
}

#[test]
fn transcript_review_modal_applies_heard_word_fixes() {
    let mut h = TestHarness::new();
    let s = h.seed_song("תמלול", "זמר", None);
    let transcript = json!({
        "words": [
            {"text": "שלום", "start": 1.0, "end": 2.1},
            {"text": "עולם!", "start": 2.3, "end": 3.5},
            {"text": "חדש", "start": 3.7, "end": 4.9}
        ]
    });
    storage::save_transcript(&s.id, &transcript).unwrap();

    h.model.dispatch(Action::EditSong(s.id.clone()));
    h.model.dispatch(Action::StudioOpenTranscriptReview);
    assert_eq!(h.model.modal, ActiveModal::TranscriptReview);
    assert!(!h.model.transcript_review.entries.is_empty());

    // Find entry for "יפה" and accept heard word "חדש"
    if let Some((idx, _)) = h
        .model
        .transcript_review
        .entries
        .iter()
        .enumerate()
        .find(|(_, e)| e.edited.contains("יפה"))
    {
        h.model.dispatch(Action::ReviewUseHeard(idx));
    }
    h.model.dispatch(Action::ReviewApply);
    assert_eq!(h.model.modal, ActiveModal::None);
    assert!(h.model.studio.lyrics_text.contains("חדש"));
}

#[test]
fn setlist_crud_reorder_bpm_sort_and_delete() {
    let mut h = TestHarness::new();
    let fast = h.seed_song("שיר מהיר", "אמן א", Some(135.0));
    let slow = h.seed_song("שיר איטי", "אמן ב", Some(78.0));
    let mid = h.seed_song("שיר בינוני", "אמן ג", Some(102.0));

    h.model.dispatch(Action::SelectTab(Tab::Setlist));
    h.model.dispatch(Action::SetlistNew);
    h.model.dispatch(Action::SetlistSetName("ערב קיץ".into()));
    h.model.dispatch(Action::SetlistAddSong(fast.id.clone()));
    h.model.dispatch(Action::SetlistAddSong(slow.id.clone()));
    h.model.dispatch(Action::SetlistAddSong(mid.id.clone()));
    assert_eq!(
        h.model.setlist.song_ids,
        vec![fast.id.clone(), slow.id.clone(), mid.id.clone()]
    );
    assert!((h.model.setlist_total_duration() - 36.0).abs() < 0.01);

    // Move index 1 ("slow") up to index 0
    h.model
        .dispatch(Action::SetlistMoveSong { idx: 1, delta: -1 });
    assert_eq!(h.model.setlist.song_ids[0], slow.id);

    // Sort by BPM ascending: slow (78), mid (102), fast (135)
    h.model.dispatch(Action::SetlistSortByBpm);
    assert_eq!(
        h.model.setlist.song_ids,
        vec![slow.id.clone(), mid.id.clone(), fast.id.clone()]
    );

    // Delete performance
    let pid = h.model.setlist.editing_id.clone().unwrap();
    h.model
        .dispatch(Action::OpenConfirmDelete(DeleteTarget::Performance {
            id: pid.clone(),
            name: "ערב קיץ".into(),
        }));
    h.model.dispatch(Action::ConfirmDelete);
    assert!(storage::get_performance(&pid).is_none());
}

#[test]
fn quick_preview_promotes_seamlessly_to_fullscreen_stage() {
    let mut h = TestHarness::new();
    let s = h.seed_song("מעבר מהיר", "אמן", Some(96.0));

    h.model.dispatch(Action::OpenQuickPreview(s.id.clone()));
    assert_eq!(h.model.modal, ActiveModal::QuickPreview);
    assert!(h.model.preview.frame_bmp.is_some());

    // Seek to 4.2s in Quick Preview, then promote to Fullscreen Live Stage
    h.model.dispatch(Action::PreviewSeek(4.2));
    assert!((h.model.preview.current_time - 4.2).abs() < 0.05);

    h.model.dispatch(Action::PreviewToFullscreen);
    assert_eq!(h.model.modal, ActiveModal::None);
    assert!(h.model.stage.open);
    assert!((h.model.stage.current_time - 4.2).abs() < 0.05);
    assert!(h.model.stage.frame_bmp.is_some());

    // Escape closes Live Stage cleanly
    h.model.dispatch(Action::KeyPress(KeyAction::Escape));
    assert!(!h.model.stage.open);
}

#[test]
fn live_stage_setlist_stepping_and_keyboard_shortcuts() {
    let mut h = TestHarness::new();
    let s1 = h.seed_song("שיר ראשון", "אמן 1", None);
    let s2 = h.seed_song("שיר שני", "אמן 2", None);

    h.model.dispatch(Action::SetlistNew);
    h.model.dispatch(Action::SetlistAddSong(s1.id.clone()));
    h.model.dispatch(Action::SetlistAddSong(s2.id.clone()));
    h.model.dispatch(Action::StartStageSetlist);
    assert!(h.model.stage.open);
    assert_eq!(h.model.stage.song_index, 0);

    // Step verse forward (1.0 -> 6.0)
    h.model.dispatch(Action::StageSeek(1.2));
    h.model.dispatch(Action::KeyPress(KeyAction::Down));
    assert!((h.model.stage.current_time - 6.0).abs() < 0.05);

    // Next song via PageDown, previous via PageUp
    h.model.dispatch(Action::KeyPress(KeyAction::PageDown));
    assert_eq!(h.model.stage.song_index, 1);
    h.model.dispatch(Action::KeyPress(KeyAction::PageUp));
    assert_eq!(h.model.stage.song_index, 0);

    // Space toggles play/pause
    let was_playing = h.model.stage.is_playing;
    h.model.dispatch(Action::KeyPress(KeyAction::Space));
    assert_eq!(h.model.stage.is_playing, !was_playing);

    h.model.dispatch(Action::StageExit);
    assert!(!h.model.stage.open);
}

#[test]
fn stage_slide_renderer_produces_gradual_word_fill_frames() {
    let mut h = TestHarness::new();
    let s = h.seed_song("מילוי הדרגתי", "אמן", None);
    let mut renderer = StageSlideRenderer::default();

    // During word "שלום" (1.0..2.2), start vs middle vs end should produce valid BMPs
    let bmp_start = renderer
        .render_at(&s, 12.0, 1.05, 4, None)
        .expect("start bmp");
    let bmp_mid = renderer
        .render_at(&s, 12.0, 1.60, 4, None)
        .expect("mid bmp");
    let bmp_end = renderer
        .render_at(&s, 12.0, 2.15, 4, None)
        .expect("end bmp");

    assert_eq!(&bmp_start[0..2], b"BM");
    assert_eq!(&bmp_mid[0..2], b"BM");
    assert_eq!(&bmp_end[0..2], b"BM");
    // Gradual fill renders distinct pixel buffers as the highlight progresses across the word
    assert_ne!(&bmp_start[54..], &bmp_mid[54..]);
    assert_ne!(&bmp_mid[54..], &bmp_end[54..]);
}

#[test]
fn modals_open_and_close_cleanly() {
    let mut h = TestHarness::new();
    let modals = [
        (Action::OpenVideoImport, ActiveModal::VideoImport),
        (Action::OpenCsvImport, ActiveModal::CsvImport),
        (
            Action::StudioOpenYoutubeSearch(SearchTarget::Karaoke),
            ActiveModal::YoutubeSearch,
        ),
        (Action::OpenSettings, ActiveModal::Settings),
        (Action::OpenShortcutsHelp, ActiveModal::ShortcutsHelp),
    ];
    for (open_action, expected) in modals {
        h.model.dispatch(open_action);
        assert_eq!(h.model.modal, expected);
        h.model.dispatch(Action::KeyPress(KeyAction::Escape));
        assert_eq!(h.model.modal, ActiveModal::None);
    }
}

#[test]
fn pptx_export_modal_generates_real_valid_pptx_file() {
    let mut h = TestHarness::new();
    let s = h.seed_song("שיר למצגת", "אמן", Some(90.0));

    h.model
        .dispatch(Action::OpenPptxExport(ExportTarget::Song(s.id.clone())));
    assert_eq!(h.model.modal, ActiveModal::PptxExport);
    h.model.dispatch(Action::PptxSetWordAnimation(true));
    h.model.dispatch(Action::PptxSetWaitForClick(false));
    h.model.dispatch(Action::PptxRunExport);

    // Poll Tick until background export finishes (debug-build 1080p aurora render takes ~3-5s)
    for _ in 0..300 {
        h.model.dispatch(Action::Tick);
        if !h.model.pptx_modal.busy {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    assert!(!h.model.pptx_modal.busy);
    let out = h
        .model
        .pptx_modal
        .last_output
        .clone()
        .expect("pptx output path");
    assert!(out.exists());
    let bytes = std::fs::read(&out).unwrap();
    assert_eq!(&bytes[0..2], b"PK", "PPTX must be a valid ZIP archive");
}
