//! Headless end-to-end Slint UI tests using `i-slint-backend-testing`.
//!
//! Runs directly inside `cargo test --lib` with no display server required, exercising real
//! `AppWindow` callbacks, reactive properties, `ModelRc` lists, and `storage`/`ui_settings`/`pptx`
//! persistence against an isolated temporary `SINGALONG_HOME`.
//!
//! Slint binds its platform singleton to the thread that initialized it; all UI test closures are
//! dispatched onto one dedicated UI worker thread so parallel `cargo test --lib` runs cleanly.

use std::rc::Rc;
use std::sync::{mpsc, OnceLock};
use std::thread;

use serde_json::json;
use slint::Model;

use super::audio_player::encode_wav_mono;
use super::importers::parse_search_results;
use super::{build_app, AppWindow};
use crate::song::{Line, Word};
use crate::{config, sample, storage, ui_settings};

type UiJob = Box<dyn FnOnce() + Send>;

static UI_THREAD: OnceLock<mpsc::Sender<UiJob>> = OnceLock::new();

fn run_on_ui_thread<F>(f: F)
where
    F: FnOnce(AppWindow, Rc<std::cell::RefCell<super::state::AppState>>) + Send + 'static,
{
    let tx = UI_THREAD.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<UiJob>();
        thread::spawn(move || {
            i_slint_backend_testing::init_no_event_loop();
            let _temp_home = tempfile::tempdir().expect("tempdir for Slint UI tests");
            config::init(_temp_home.path().to_path_buf());
            sample::seed_sample_data_if_empty();
            while let Ok(job) = rx.recv() {
                if storage::get_song("od-lo-tamu").is_none() {
                    sample::seed_sample_data_if_empty();
                }
                job();
            }
        });
        tx
    });

    let (done_tx, done_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    tx.send(Box::new(move || {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let rt = Rc::new(tokio::runtime::Runtime::new().expect("tokio runtime"));
            let (ui, st) = build_app(rt, false);
            f(ui, st);
        }));
        let out = res.map_err(|payload| {
            payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic in UI test".into())
        });
        let _ = done_tx.send(out);
    }))
    .expect("UI test worker running");

    if let Err(msg) = done_rx.recv().expect("UI test completed") {
        panic!("{}", msg);
    }
}

#[test]
fn ui_theme_switching_persists_to_ui_settings() {
    run_on_ui_thread(|ui, _st| {
        ui.invoke_set_theme("light".into());
        assert_eq!(ui.get_theme_mode(), "light");
        assert_eq!(ui_settings::theme(), "light");

        ui.invoke_set_theme("dark".into());
        assert_eq!(ui.get_theme_mode(), "dark");
        assert_eq!(ui_settings::theme(), "dark");

        ui.invoke_set_theme("original".into());
        assert_eq!(ui.get_theme_mode(), "original");
        assert_eq!(ui_settings::theme(), "original");
    });
}

#[test]
fn ui_library_search_bpm_modal_and_delete() {
    run_on_ui_thread(|ui, _st| {
        assert!(ui.get_library_total_count() >= 2);

        // Search Hebrew title
        ui.invoke_library_search_changed("פלאייך".into());
        let songs = ui.get_songs();
        assert_eq!(songs.row_count(), 1);
        assert_eq!(songs.row_data(0).unwrap().id, "od-lo-tamu");

        // Search English artist
        ui.invoke_library_search_changed("Ben E. King".into());
        assert_eq!(ui.get_songs().row_count(), 1);
        assert_eq!(ui.get_songs().row_data(0).unwrap().id, "stand-by-me");

        // Clear search
        ui.invoke_library_search_changed("".into());
        assert!(ui.get_songs().row_count() >= 2);

        // BPM modal: invalid input stays open with error toast; valid input updates storage
        ui.invoke_open_bpm_modal("stand-by-me".into());
        assert!(ui.get_bpm_modal_open());
        ui.invoke_bpm_modal_save("999".into());
        assert!(ui.get_bpm_modal_open());
        assert_eq!(ui.get_toast_kind(), "error");

        ui.invoke_bpm_modal_save("118".into());
        assert!(!ui.get_bpm_modal_open());
        assert_eq!(
            storage::get_song("stand-by-me").unwrap().bpm.value(),
            Some(118.0)
        );

        // Clear BPM
        ui.invoke_open_bpm_modal("stand-by-me".into());
        ui.invoke_bpm_modal_clear();
        assert!(!ui.get_bpm_modal_open());
        assert_eq!(storage::get_song("stand-by-me").unwrap().bpm.value(), None);
    });
}

#[test]
fn ui_studio_create_reconcile_tap_sync_nudge_and_save() {
    run_on_ui_thread(|ui, _st| {
        ui.invoke_new_song_clicked();
        assert_eq!(ui.get_active_tab(), "studio");
        assert_eq!(ui.get_studio_verse_count(), 0);

        ui.invoke_studio_title_changed("שיר בדיקה זמני".into());
        ui.invoke_studio_artist_changed("אמן בדיקה".into());
        ui.invoke_studio_lyrics_changed(
            "שורה ראשונה בבית א\nשורה שנייה בבית א\n\nבית שני כאן".into(),
        );
        assert_eq!(ui.get_studio_verse_count(), 2);

        // Tap-to-sync verse 1 at 2.0s and verse 2 at 10.0s
        ui.invoke_studio_seek(2.0);
        ui.invoke_studio_tap_sync();
        ui.invoke_studio_seek(10.0);
        ui.invoke_studio_tap_sync();

        let verses = ui.get_studio_verses();
        assert!(verses.row_data(0).unwrap().is_timed);
        assert_eq!(verses.row_data(0).unwrap().start_text, "00:02.0");
        assert_eq!(verses.row_data(1).unwrap().start_text, "00:10.0");

        // Nudge verse 1 by +0.5s
        ui.invoke_studio_verse_nudge(0, 0.5);
        assert_eq!(
            ui.get_studio_verses().row_data(0).unwrap().start_text,
            "00:02.5"
        );

        // Insert a middle verse -> verse 1 & verse 3 keep their timings!
        ui.invoke_studio_lyrics_changed(
            "שורה ראשונה בבית א\nשורה שנייה בבית א\n\nבית אמצעי חדש\n\nבית שני כאן".into(),
        );
        let verses = ui.get_studio_verses();
        assert_eq!(verses.row_count(), 3);
        assert_eq!(verses.row_data(0).unwrap().start_text, "00:02.5");
        assert!(!verses.row_data(1).unwrap().is_timed);
        assert_eq!(verses.row_data(2).unwrap().start_text, "00:10.0");

        // Save to library & verify persisted
        ui.invoke_studio_save();
        let saved_id = ui.get_studio_song_id().to_string();
        assert!(!saved_id.is_empty());
        let loaded = storage::get_song(&saved_id).expect("saved song exists");
        assert_eq!(loaded.title(), "שיר בדיקה זמני");
        assert_eq!(loaded.verses.len(), 3);
        assert_eq!(loaded.verses[0].start_time, Some(2.5));

        // Clean up test song via UI delete
        ui.invoke_delete_song(saved_id.clone().into());
        assert!(storage::get_song(&saved_id).is_none());
    });
}

#[test]
fn ui_studio_word_editor_and_live_karaoke_preview() {
    run_on_ui_thread(|ui, st| {
        ui.invoke_edit_song("od-lo-tamu".into());
        {
            let mut st_mut = st.borrow_mut();
            st_mut.studio.song.verses[0].lines = Some(vec![Line {
                text: Some("ארצנו הקטנטונת".into()),
                start_time: Some(1.5),
                end_time: Some(3.5),
                words: Some(vec![
                    Word {
                        text: Some("ארצנו".into()),
                        start_time: Some(1.5),
                        end_time: Some(2.4),
                        ..Word::default()
                    },
                    Word {
                        text: Some("הקטנטונת".into()),
                        start_time: Some(2.4),
                        end_time: Some(3.5),
                        ..Word::default()
                    },
                ]),
                ..Line::default()
            }]);
            super::state::sync_studio_ui(&ui, &mut st_mut, false);
        }

        // Expand word editor for verse 0
        ui.invoke_studio_verse_toggle_words(0);
        assert_eq!(ui.get_studio_word_editor_verse(), 0);
        assert_eq!(ui.get_studio_selected_word_index(), 0);
        assert_eq!(ui.get_studio_word_chips().row_count(), 2);

        // Step to word 1 (start 2.40 -> +0.05 = 2.45s, end 3.20s)
        ui.invoke_studio_word_step(1);
        assert_eq!(ui.get_studio_selected_word_index(), 1);
        ui.invoke_studio_word_nudge(0.05);

        // Seek halfway through word 0 (start 1.50, end 2.45 -> t = 1.975 is ~50% filled)
        ui.invoke_studio_seek(1.975);
        assert!(ui.get_studio_preview_has_words());
        let klines = ui.get_studio_preview_karaoke_lines();
        assert_eq!(klines.row_count(), 1);
        let line0 = klines.row_data(0).unwrap();
        assert!(line0.is_rtl);
        assert_eq!(line0.words.row_count(), 2);
        // RTL visual order: index 0 (left) is word 1 ("הקטנטונת"), index 1 (right) is word 0 ("ארצנו")
        let left_w = line0.words.row_data(0).unwrap();
        let right_w = line0.words.row_data(1).unwrap();
        assert_eq!(left_w.text, "הקטנטונת");
        assert_eq!(left_w.fill, 0.0);
        assert!(left_w.gap_after);
        assert_eq!(right_w.text, "ארצנו");
        assert!(
            right_w.fill > 0.4 && right_w.fill < 0.6,
            "expected ~50% gradual mid-word fill, got {}",
            right_w.fill
        );
        assert!(!right_w.gap_after);

        // Seek halfway through word 1 (t = 2.825 -> word 0 = 1.0, word 1 ≈ 0.5)
        ui.invoke_studio_seek(2.825);
        let line0_mid = ui.get_studio_preview_karaoke_lines().row_data(0).unwrap();
        let left_mid = line0_mid.words.row_data(0).unwrap();
        let right_mid = line0_mid.words.row_data(1).unwrap();
        assert_eq!(right_mid.fill, 1.0);
        assert!(
            left_mid.fill > 0.4 && left_mid.fill < 0.6,
            "expected ~50% gradual fill on second word, got {}",
            left_mid.fill
        );
    });
}

#[test]
fn ui_studio_theme_color_picker_and_real_backdrop() {
    run_on_ui_thread(|ui, _st| {
        ui.invoke_edit_song("od-lo-tamu".into());
        ui.invoke_studio_song_theme_changed("aurora".into());
        assert_eq!(ui.get_studio_song_theme(), "aurora");
        assert!(ui.get_studio_has_preview_bg());

        // Open visual color picker for background color, pick a preset, confirm
        ui.invoke_studio_open_color_picker("bg".into());
        assert!(ui.get_color_modal_open());
        ui.invoke_color_modal_preset("#1E1B4B".into());
        assert_eq!(ui.get_color_modal_hex(), "#1E1B4B");
        ui.invoke_color_modal_confirm();
        assert!(!ui.get_color_modal_open());
        assert_eq!(ui.get_studio_bg_hex(), "#1E1B4B");

        // Toggle text background & reset colors
        ui.invoke_studio_toggle_text_bg();
        assert!(ui.get_studio_text_bg_on());
        ui.invoke_studio_reset_colors();
        assert!(!ui.get_studio_text_bg_on());
        assert_eq!(ui.get_studio_bg_hex(), "#0B1120");
    });
}

#[test]
fn ui_studio_audio_cut_validation() {
    run_on_ui_thread(|ui, _st| {
        ui.invoke_edit_song("od-lo-tamu".into());
        // Song is 22s long: cut start at 4s -> valid
        ui.invoke_studio_seek(4.0);
        ui.invoke_studio_cut_start();
        assert!(ui.get_studio_has_cut());

        // Trying to cut end at 6s (< 5s kept) must fail with error toast
        ui.invoke_studio_seek(6.0);
        ui.invoke_studio_cut_end();
        assert_eq!(ui.get_toast_kind(), "error");

        // Valid cut end at 18s
        ui.invoke_studio_seek(18.0);
        ui.invoke_studio_cut_end();
        assert!(ui.get_studio_has_cut());

        // Clear cut
        ui.invoke_studio_cut_clear();
        assert!(!ui.get_studio_has_cut());
    });
}

#[test]
fn ui_studio_transcript_review_workflow() {
    run_on_ui_thread(|ui, st| {
        ui.invoke_edit_song("stand-by-me".into());
        {
            let mut st_mut = st.borrow_mut();
            st_mut.studio.transcript = Some(json!({
                "offset_seconds": 0.0,
                "words": [
                    {"text": "When", "start": 1.7, "type": "word"},
                    {"text": "the", "start": 2.0, "type": "word"},
                    {"text": "evening", "start": 2.3, "type": "word"}
                ]
            }));
            super::state::sync_studio_ui(&ui, &mut st_mut, false);
        }
        assert!(ui.get_studio_has_transcript());

        ui.invoke_studio_review_transcript();
        assert!(ui.get_tr_modal_open());
        assert!(ui.get_tr_modal_items().row_count() >= 3);

        // Accept all heard suggestions and apply -> "night" becomes "evening"
        ui.invoke_tr_accept_all();
        ui.invoke_tr_apply();
        assert!(!ui.get_tr_modal_open());
        assert!(ui.get_studio_raw_lyrics().contains("evening"));
    });
}

#[test]
fn ui_setlist_crud_reorder_bpm_sort_and_delete() {
    run_on_ui_thread(|ui, _st| {
        let _ = storage::set_bpm("od-lo-tamu", Some(95.0));
        let _ = storage::set_bpm("stand-by-me", Some(120.0));

        ui.invoke_switch_tab("setlist".into());
        ui.invoke_new_performance();
        assert!(ui.get_setlist_editor_open());

        ui.invoke_perf_title_changed("הופעת בדיקה".into());
        ui.invoke_perf_date_changed("02/12/2026".into());
        ui.invoke_add_song_to_queue("stand-by-me".into());
        ui.invoke_add_song_to_queue("od-lo-tamu".into());
        assert_eq!(ui.get_perf_song_count(), 2);

        // Verify order: stand-by-me (120) then od-lo-tamu (95)
        assert_eq!(ui.get_perf_queue().row_data(0).unwrap().id, "stand-by-me");

        // Sort by BPM -> od-lo-tamu (95) comes first!
        ui.invoke_order_by_bpm();
        assert_eq!(ui.get_perf_queue().row_data(0).unwrap().id, "od-lo-tamu");

        // Move song 0 down -> stand-by-me back at index 0
        ui.invoke_move_song_down(0);
        assert_eq!(ui.get_perf_queue().row_data(0).unwrap().id, "stand-by-me");

        // Verify autosaved in storage
        let pid = ui.get_current_perf_id().to_string();
        assert!(!pid.is_empty());
        assert!(storage::get_performance(&pid).is_some());

        // Delete test performance
        ui.invoke_delete_performance();
        assert!(!ui.get_setlist_editor_open());
        assert!(storage::get_performance(&pid).is_none());
    });
}

#[test]
fn ui_quick_preview_and_live_stage_navigation() {
    run_on_ui_thread(|ui, _st| {
        ui.invoke_quick_preview_song("od-lo-tamu".into());
        assert!(ui.get_preview_modal_open());
        assert_eq!(ui.get_preview_modal_title(), "עוד לא תמו כל פלאייך");

        // Seek mid-song in Quick Preview (verse 2: 8.0..14.5s) and verify seamless handoff
        ui.invoke_preview_modal_seek(10.0);
        assert!(ui.get_preview_modal_current_time() >= 9.5);

        // Transition from Quick Preview to Fullscreen Live Stage without resetting playback
        ui.invoke_preview_modal_fullscreen();
        assert!(!ui.get_preview_modal_open());
        assert!(ui.get_stage_open());
        assert!(
            ui.get_stage_current_time() >= 9.5,
            "fullscreen handoff should preserve playback position, got {}",
            ui.get_stage_current_time()
        );
        assert_eq!(ui.get_stage_verse_counter(), "(2/3)");

        // Step verses manually
        ui.invoke_stage_next_verse();
        assert!(!ui.get_stage_auto_sync());
        assert_eq!(ui.get_stage_verse_counter(), "(3/3)");
        ui.invoke_stage_prev_verse();
        assert_eq!(ui.get_stage_verse_counter(), "(2/3)");

        // Close stage
        ui.invoke_stage_close();
        assert!(!ui.get_stage_open());
    });
}

#[test]
fn ui_modals_open_and_close_cleanly() {
    run_on_ui_thread(|ui, _st| {
        ui.invoke_open_video_import();
        assert!(ui.get_video_import_open());
        ui.invoke_video_import_close();
        assert!(!ui.get_video_import_open());

        ui.invoke_open_csv_import();
        assert!(ui.get_csv_modal_open());
        ui.invoke_csv_modal_close();
        assert!(!ui.get_csv_modal_open());

        ui.invoke_request_export_song_pptx("od-lo-tamu".into());
        assert!(ui.get_pptx_modal_open());
        ui.invoke_pptx_modal_cancel();
        assert!(!ui.get_pptx_modal_open());

        ui.invoke_request_export_song_video("od-lo-tamu".into());
        assert!(ui.get_video_modal_open());
        ui.invoke_video_modal_cancel();
        assert!(!ui.get_video_modal_open());
    });
}

#[test]
fn ui_wav_encoder_and_search_results_parser() {
    let wav = encode_wav_mono(&[0.0, 0.5, -0.5, 1.0], 16000);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(wav.len(), 44 + 8);

    let map: serde_json::Map<String, serde_json::Value> = serde_json::from_value(json!({
        "pick": {
            "title": "Stand By Me Karaoke",
            "channel": "SingKing",
            "duration_seconds": 185,
            "view_count": 2_500_000,
            "url": "https://www.youtube.com/watch?v=abc"
        },
        "alternatives": [
            {
                "title": "Stand By Me Instrumental",
                "channel": "Alt",
                "duration_seconds": 180,
                "view_count": 45_000,
                "url": "https://www.youtube.com/watch?v=def"
            }
        ]
    }))
    .unwrap();
    let picks = parse_search_results(&map);
    assert_eq!(picks.len(), 2);
    assert!(picks[0].is_top);
    assert_eq!(picks[0].duration, "03:05");
    assert!(!picks[1].is_top);
}

#[test]
fn ui_real_pptx_export_modal_generates_deck() {
    run_on_ui_thread(|ui, _st| {
        config::clear_exports();
        ui.invoke_request_export_song_pptx("od-lo-tamu".into());
        assert!(ui.get_pptx_modal_open());
        ui.invoke_pptx_modal_confirm(true, true);
        assert!(!ui.get_pptx_modal_open());
        assert!(ui.get_export_progress_open());

        // Wait up to 10s for the background PPTX thread to write the .pptx file
        let dir = &config::paths().presentations;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut found = false;
        while std::time::Instant::now() < deadline {
            if let Ok(entries) = std::fs::read_dir(dir) {
                if entries
                    .flatten()
                    .any(|e| e.path().extension().is_some_and(|x| x == "pptx"))
                {
                    found = true;
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(found, "expected generated .pptx in {}", dir.display());
    });
}
