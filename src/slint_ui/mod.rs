//! Full native Slint UI for Sing-Along Studio.
//!
//! Replaces the WebView2 desktop shell with a direct in-process Slint 1.19 UI backed by
//! `cpal` (audio playback + microphone recording), `h264::FrameReader` (MP4 video playback),
//! `rfd` (native file/Save As dialogs), and all `singalong` backend modules.

pub mod audio_player;
pub mod exports;
pub mod importers;
pub mod state;
pub mod verses;
pub mod video_player;
pub mod win_media;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{Map, Value};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};

use crate::theme::{hex_to_rgb, is_hex_color, Theme as SongTheme};
use crate::{
    audio, auto_timing, bpm, config, csv_import, gemini_background, gemini_lyrics, karaoke_search,
    pptx, py, sample, storage, ui_settings, update, video, vocals, youtube,
};

use audio_player::{list_input_devices, mic_level_label};
use importers::{
    import_local_video, import_youtube_video, parse_search_results, run_csv_import_job, SearchPick,
};
use state::{
    format_mm_ss, load_stage_song_media, persist_setlist, refresh_library,
    refresh_performances_list, render_song_backdrop, rgb_to_hex, show_toast, sync_preview_modal,
    sync_setlist_editor, sync_stage_ui, sync_studio_ui, sync_transcript_review_modal, AppState,
    ExportTarget, QuickPreviewState, SearchTarget, SetlistState, StageState, StudioState,
};
use verses::{
    apply_auto_timing_response, apply_transcript_review, build_transcript_review,
    first_untimed_index, flat_words, move_verse_start, reconcile_verses, set_word_start,
    split_lyrics_into_verses, verse_has_words, AudioCut,
};

slint::include_modules!();

/// First-run desktop home setup: ensures `.env` exists and configures file logging on Windows.
fn prepare_home(home: &Path) {
    let _ = std::fs::create_dir_all(home);
    let env_file = home.join(".env");
    if !env_file.exists() {
        let _ = std::fs::write(&env_file, include_str!("../../.env.example"));
    }
    #[cfg(windows)]
    crate::log::to_file(&home.join("logs").join("app.log"));
}

/// Shared UI construction used by both `run()` and headless UI tests (`mod tests`).
pub(crate) fn build_app(
    rt: Rc<tokio::runtime::Runtime>,
    interactive_dialogs: bool,
) -> (AppWindow, Rc<RefCell<AppState>>) {
    let ui = AppWindow::new().expect("create Slint AppWindow");
    let state = Rc::new(RefCell::new(AppState {
        interactive_dialogs,
        ..AppState::default()
    }));

    // Initial theme & data load
    let saved_theme = ui_settings::theme();
    ui.set_theme_mode(saved_theme.into());
    {
        let st = state.borrow();
        refresh_library(&ui, &st);
        refresh_performances_list(&ui, &st);
    }

    wire_global_callbacks(&ui, &state);
    wire_library_callbacks(&ui, &state, &rt);
    wire_export_callbacks(&ui, &state);
    wire_import_callbacks(&ui, &state, &rt);
    wire_studio_callbacks(&ui, &state, &rt);
    wire_setlist_callbacks(&ui, &state);
    wire_stage_and_preview_callbacks(&ui, &state);
    wire_modal_callbacks(&ui, &state);

    (ui, state)
}

/// Launches the native Sing-Along Studio Slint desktop window.
pub fn run(screenshot_dir: Option<PathBuf>) {
    let is_desktop = cfg!(windows) && screenshot_dir.is_none();
    let home = config::default_home(is_desktop);
    if is_desktop {
        prepare_home(&home);
        let _after_update = update::finish_previous_update();
    }
    config::init(home);
    config::clear_exports();
    sample::seed_sample_data_if_empty();
    bpm::enqueue_missing();

    let rt = Rc::new(tokio::runtime::Runtime::new().expect("tokio runtime"));
    if is_desktop {
        rt.spawn(update::check_at_startup());
    }

    let interactive = screenshot_dir.is_none();
    let (ui, state) = build_app(Rc::clone(&rt), interactive);

    // 60 fps UI tick: smooth gradual word fill, audio/video sync, mic meter, background job progress
    let tick_timer = Timer::default();
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(&state);
        tick_timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            let Some(ui) = ui_w.upgrade() else { return };
            tick_ui(&ui, &mut st.borrow_mut());
        });
    }

    // Optional automated screenshot tour (`--screenshot <dir>`)
    let shot_timer = Timer::default();
    if let Some(out_dir) = screenshot_dir {
        start_screenshot_tour(&shot_timer, &ui, &state, out_dir);
    }

    ui.run().expect("run Slint event loop");
}

// ---------------------------------------------------------------------------
// Periodic UI tick (30 fps)
// ---------------------------------------------------------------------------

fn tick_ui(ui: &AppWindow, st: &mut AppState) {
    // 1. Toast auto-dismiss
    if let Some(until) = st.toast_until {
        if Instant::now() >= until {
            ui.set_toast_visible(false);
            st.toast_until = None;
        }
    }

    // 2. Background BPM refresh while any song lacks BPM
    let should_poll_bpm = st
        .last_bpm_poll
        .is_none_or(|t| t.elapsed() >= Duration::from_secs(3));
    if should_poll_bpm {
        st.last_bpm_poll = Some(Instant::now());
        if ui.get_active_tab() == "library" {
            let songs = storage::list_songs(None);
            if songs.iter().any(|s| {
                s.bpm.is_not_detected()
                    && (s.has_audio.unwrap_or(false) || s.has_video.unwrap_or(false))
            }) {
                refresh_library(ui, st);
            }
        }
    }

    // 3. Video export progress bar
    if let Some(prog) = &st.active_video_progress {
        if ui.get_export_progress_open() {
            let frac = prog.load(Ordering::Relaxed) as f32 / 1000.0;
            ui.set_export_progress_value(frac);
            ui.set_export_progress_text(
                format!("מקודד וידאו H.264... {}%", (frac * 100.0).round() as i32).into(),
            );
        } else {
            st.active_video_progress = None;
        }
    }

    // 4. Vocal removal progress bar
    if let Some(vp) = st.studio.vocals_progress.clone() {
        if let Ok(guard) = vp.lock() {
            ui.set_studio_vocals_progress(guard.0);
            ui.set_studio_vocals_status(guard.1.clone().into());
        }
    }

    // 5. CSV batch import progress
    let csv_snapshot = st.csv_progress.lock().ok().map(|p| p.clone());
    if let Some(p) = csv_snapshot {
        ui.set_csv_running(p.running);
        ui.set_csv_done(p.done);
        if p.running || p.done {
            ui.set_csv_position_text(format!("{} מתוך {}", p.index, p.total).into());
            let frac = if p.total > 0 {
                p.index as f32 / p.total as f32
            } else {
                0.0
            };
            ui.set_csv_progress(frac);
            ui.set_csv_current_song(p.current_song.into());
            ui.set_csv_step_text(p.step.into());
            ui.set_csv_imported_count(p.imported as i32);
            ui.set_csv_skipped_count(p.skipped as i32);
            ui.set_csv_failed_count(p.failed as i32);
            ui.set_csv_failures_text(p.recent_failures.join("\n").into());
            ui.set_csv_error_text(p.fatal_error.unwrap_or_default().into());
            if p.done && ui.get_active_tab() == "library" {
                refresh_library(ui, st);
            }
        }
    }

    // 6. Live microphone level meter
    if st.studio.mic.is_active() {
        let lvl = st.studio.mic.current_level();
        ui.set_studio_mic_level(lvl);
        if !st.studio.is_recording {
            ui.set_studio_mic_level_text(mic_level_label(lvl).into());
        }
    }

    // 7. Studio playback clock & auto-stop recording when karaoke finishes
    if st.studio.player.is_playing() && !st.stage.open && !st.preview.open {
        let finished = st.studio.player.take_finished();
        if finished && st.studio.is_recording {
            finish_studio_recording(ui, st);
        } else {
            sync_studio_ui(ui, st, false);
        }
    }

    // 8. Quick Preview Modal playback
    if st.preview.open
        && (st.preview.player.is_playing()
            || st.preview.video.is_open()
            || st.preview.player.has_native_video())
    {
        let _ = st.preview.player.take_finished();
        sync_preview_modal(ui, st);
    }

    // 9. Fullscreen Live Stage playback + auto-advance to next song
    if st.stage.open
        && (st.stage.player.is_playing()
            || st.stage.video.is_open()
            || st.stage.player.has_native_video())
    {
        if st.stage.player.take_finished() && st.stage.song_index + 1 < st.stage.songs.len() {
            st.stage.song_index += 1;
            st.stage.verse_index = 0;
            load_stage_song_media(st, true);
        }
        sync_stage_ui(ui, st);
    }

    // 10. Desktop self-update status check
    if st.interactive_dialogs && !st.update_dismissed && !ui.get_update_modal_open() {
        let status = update::status_json();
        if status.get("state").and_then(Value::as_str) == Some("available") {
            ui.set_update_status_text(
                "פורסמה גרסה חדשה של האפליקציה. להוריד ולהתקין אותה עכשיו? האפליקציה תיסגר ותיפתח מחדש."
                    .into(),
            );
            ui.set_update_modal_open(true);
        }
    }
    if ui.get_update_installing() {
        let status = update::status_json();
        if let Some(err) = status.get("error").and_then(Value::as_str) {
            ui.set_update_installing(false);
            ui.set_update_error_text(err.into());
        }
    }
}

// ---------------------------------------------------------------------------
// Global & Nav Callbacks
// ---------------------------------------------------------------------------

fn wire_global_callbacks(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    {
        let ui_w = ui.as_weak();
        ui.on_set_theme(move |mode| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mode_s = mode.to_string();
            ui.set_theme_mode(mode);
            let mut changes = Map::new();
            changes.insert("theme".into(), Value::String(mode_s));
            let _ = ui_settings::update(changes);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_switch_tab(move |tab| {
            let Some(ui) = ui_w.upgrade() else { return };
            let tab_s = tab.to_string();
            ui.set_active_tab(tab);
            let mut st = st.borrow_mut();
            if tab_s != "studio" {
                st.studio.player.pause();
                st.studio.mic.stop();
            }
            if tab_s == "library" {
                refresh_library(&ui, &st);
            } else if tab_s == "studio" {
                sync_studio_ui(&ui, &mut st, false);
            } else if tab_s == "setlist" {
                if st.setlist.editor_open {
                    sync_setlist_editor(&ui, &st, false);
                } else {
                    refresh_performances_list(&ui, &st);
                }
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_dismiss_toast(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_toast_visible(false);
                st.borrow_mut().toast_until = None;
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Library Callbacks
// ---------------------------------------------------------------------------

fn wire_library_callbacks(
    ui: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    _rt: &Rc<tokio::runtime::Runtime>,
) {
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_library_search_changed(move |q| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.library_search = q.to_string();
            refresh_library(&ui, &st);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_new_song_clicked(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.studio = StudioState::default();
            sync_studio_ui(&ui, &mut st, true);
            ui.set_active_tab("studio".into());
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_edit_song(move |id| {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(song) = storage::get_song(&id) else {
                return;
            };
            let mut st = st.borrow_mut();
            let is_video = song.source.as_deref() == Some("video");

            let mut studio = StudioState {
                converting_video: is_video,
                audio_mode: if is_video {
                    "two_versions".into()
                } else {
                    song.extra
                        .get("audio_mode")
                        .and_then(Value::as_str)
                        .unwrap_or("two_versions")
                        .to_string()
                },
                transcript: storage::read_transcript(&song.id),
                song: song.clone(),
                ..StudioState::default()
            };

            if is_video {
                // Extract MP3 audio from the imported video so the user can convert it
                if let Some(vpath) = storage::video_path(&song.id) {
                    if let Ok(mp3) = audio::convert_to_mp3(&vpath, 192) {
                        let _ = studio.player.load_bytes(&mp3, ".mp3");
                        studio.karaoke_bytes = Some((mp3, ".mp3".into(), "שמע מתוך הסרטון".into()));
                    }
                }
            } else if let Some(apath) = song.audio_path.as_deref().map(PathBuf::from) {
                studio
                    .player
                    .load_file_async(&apath, song.duration.unwrap_or(30.0));
            } else {
                studio
                    .player
                    .set_silence_duration(song.duration.unwrap_or(30.0));
            }

            st.studio = studio;
            sync_studio_ui(&ui, &mut st, true);
            ui.set_active_tab("studio".into());
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_quick_preview_song(move |id| {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(song) = storage::get_song(&id) else {
                return;
            };
            let mut st = st.borrow_mut();
            st.studio.player.pause();
            let is_video = song.source.as_deref() == Some("video");
            let fallback_dur = song.duration.unwrap_or(30.0);
            let mut prev = QuickPreviewState {
                open: true,
                song: Some(song.clone()),
                cached_bg: if is_video {
                    None
                } else {
                    render_song_backdrop(&song, 2, None)
                },
                ..QuickPreviewState::default()
            };
            if is_video {
                if let Some(vpath) = storage::video_path(&song.id) {
                    prev.player.load_video_async(&vpath, fallback_dur);
                    if !prev.player.has_native_video() {
                        prev.video.open(&vpath);
                    }
                } else {
                    prev.player.set_silence_duration(fallback_dur);
                }
            } else if let Some(apath) = song.audio_path.as_deref().map(PathBuf::from) {
                prev.player.load_file_async(&apath, fallback_dur);
            } else {
                prev.player.set_silence_duration(fallback_dur);
            }
            prev.player.play();
            st.preview = prev;
            sync_preview_modal(&ui, &mut st);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_stage_song(move |id| {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(song) = storage::get_song(&id) else {
                return;
            };
            let mut st = st.borrow_mut();
            st.studio.player.pause();
            st.stage = StageState {
                open: true,
                songs: vec![song],
                song_index: 0,
                verse_index: 0,
                auto_sync: true,
                ..StageState::default()
            };
            load_stage_song_media(&mut st, true);
            sync_stage_ui(&ui, &mut st);
            if st.interactive_dialogs {
                ui.window().set_fullscreen(true);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_delete_song(move |id| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            if storage::delete_song(&id) {
                refresh_library(&ui, &st);
                show_toast(&ui, &mut st, "השיר נמחק מהספרייה", "success");
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_open_bpm_modal(move |id| {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(song) = storage::get_song(&id) else {
                return;
            };
            let mut st = st.borrow_mut();
            st.bpm_edit_song_id = Some(id.to_string());
            ui.set_bpm_modal_song_title(song.title().into());
            ui.set_bpm_modal_value(
                song.bpm
                    .value()
                    .map(|b| format!("{}", b.round() as i64))
                    .unwrap_or_default()
                    .into(),
            );
            ui.set_bpm_modal_open(true);
        });
    }
}

// ---------------------------------------------------------------------------
// Export Callbacks (PPTX & MP4 + Native Save As Dialog)
// ---------------------------------------------------------------------------

fn wire_export_callbacks(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_request_export_song_pptx(move |id| {
            let Some(ui) = ui_w.upgrade() else { return };
            let title = storage::get_song(&id)
                .map(|s| s.title().to_string())
                .unwrap_or_default();
            st.borrow_mut().pending_export = Some(ExportTarget::Song(id.to_string()));
            ui.set_pptx_modal_title(title.into());
            ui.set_pptx_modal_open(true);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_request_export_perf_pptx(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            persist_setlist(&ui, &mut st);
            if st.setlist.perf_id.is_empty() {
                return;
            }
            let pid = st.setlist.perf_id.clone();
            let title = st.setlist.title.clone();
            st.pending_export = Some(ExportTarget::Performance(pid));
            ui.set_pptx_modal_title(title.into());
            ui.set_pptx_modal_open(true);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_pptx_modal_cancel(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_pptx_modal_open(false);
                st.borrow_mut().pending_export = None;
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_pptx_modal_confirm(move |wait_click, word_anim| {
            let Some(ui) = ui_w.upgrade() else { return };
            ui.set_pptx_modal_open(false);
            let (target, interactive) = {
                let mut st = st.borrow_mut();
                (st.pending_export.take(), st.interactive_dialogs)
            };
            let Some(target) = target else { return };
            ui.set_export_progress_title("יוצר מצגת PowerPoint...".into());
            ui.set_export_progress_text("מכין שקופיות, שמע ואנימציות...".into());
            ui.set_export_progress_value(0.5);
            ui.set_export_progress_open(true);

            let ui_done = ui.as_weak();
            std::thread::spawn(move || {
                let res = match target {
                    ExportTarget::Song(sid) => match storage::get_song(&sid) {
                        Some(song) => {
                            let title = song.title().to_string();
                            let prefix = if song.id.is_empty() {
                                "song".into()
                            } else {
                                song.id.clone()
                            };
                            pptx::generate_presentation(
                                &[song],
                                &title,
                                &prefix,
                                None,
                                wait_click,
                                word_anim,
                            )
                        }
                        None => Err("השיר לא נמצא".into()),
                    },
                    ExportTarget::Performance(pid) => match storage::get_performance(&pid) {
                        Some(perf) => {
                            let songs = storage::performance_songs(&perf);
                            let title = py::get_str(&perf, "title", "הופעה").to_string();
                            let prefix = py::get_str(&perf, "id", "performance").to_string();
                            pptx::generate_presentation(
                                &songs,
                                &title,
                                &prefix,
                                Some(&perf),
                                wait_click,
                                word_anim,
                            )
                        }
                        None => Err("ההופעה לא נמצאה".into()),
                    },
                };
                let saved_res = res.and_then(|path| {
                    if interactive {
                        match exports::save_export_with_dialog(&path)? {
                            Some(dest) => Ok(Some(dest)),
                            None => Ok(None),
                        }
                    } else {
                        Ok(Some(path))
                    }
                });
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_done.upgrade() else { return };
                    ui.set_export_progress_open(false);
                    match saved_res {
                        Ok(Some(p)) => {
                            ui.set_toast_message(format!("✓ המצגת נשמרה: {}", p.display()).into());
                            ui.set_toast_kind("success".into());
                            ui.set_toast_visible(true);
                        }
                        Ok(None) => {
                            ui.set_toast_message("שמירת המצגת בוטלה".into());
                            ui.set_toast_kind("info".into());
                            ui.set_toast_visible(true);
                        }
                        Err(e) => {
                            ui.set_toast_message(format!("שגיאה בייצוא מצגת: {}", e).into());
                            ui.set_toast_kind("error".into());
                            ui.set_toast_visible(true);
                        }
                    }
                });
            });
        });
    }

    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_request_export_song_video(move |id| {
            let Some(ui) = ui_w.upgrade() else { return };
            let title = storage::get_song(&id)
                .map(|s| s.title().to_string())
                .unwrap_or_default();
            st.borrow_mut().pending_export = Some(ExportTarget::Song(id.to_string()));
            ui.set_video_modal_title(title.into());
            ui.set_video_modal_open(true);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_request_export_perf_video(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            persist_setlist(&ui, &mut st);
            if st.setlist.perf_id.is_empty() {
                return;
            }
            let pid = st.setlist.perf_id.clone();
            let title = st.setlist.title.clone();
            st.pending_export = Some(ExportTarget::Performance(pid));
            ui.set_video_modal_title(title.into());
            ui.set_video_modal_open(true);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_video_modal_cancel(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_video_modal_open(false);
                st.borrow_mut().pending_export = None;
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_video_modal_confirm(move |fps_str| {
            let Some(ui) = ui_w.upgrade() else { return };
            let fps_val = fps_str
                .trim()
                .parse::<f64>()
                .unwrap_or(video::DEFAULT_FRAME_RATE);
            let frame_rate = match video::check_frame_rate(fps_val) {
                Ok(f) => f,
                Err(e) => {
                    show_toast(&ui, &mut st.borrow_mut(), e, "error");
                    return;
                }
            };
            // Persist preferred FPS in ui-settings.json
            let mut changes = Map::new();
            changes.insert(
                "video_export".into(),
                serde_json::json!({ "fps": frame_rate }),
            );
            let _ = ui_settings::update(changes);

            ui.set_video_modal_open(false);
            let (target, interactive) = {
                let mut st = st.borrow_mut();
                (st.pending_export.take(), st.interactive_dialogs)
            };
            let Some(target) = target else { return };

            let progress = video::Progress::default();
            st.borrow_mut().active_video_progress = Some(progress.clone());

            ui.set_export_progress_title("יוצר סרטון קריוקי MP4...".into());
            ui.set_export_progress_text("מקודד וידאו H.264 ושמע AAC...".into());
            ui.set_export_progress_value(0.0);
            ui.set_export_progress_open(true);

            let ui_done = ui.as_weak();
            std::thread::spawn(move || {
                let res = match target {
                    ExportTarget::Song(sid) => match storage::get_song(&sid) {
                        Some(song) => {
                            let prefix = if song.id.is_empty() {
                                "karaoke".into()
                            } else {
                                song.id.clone()
                            };
                            video::generate_karaoke_video(
                                &song,
                                &prefix,
                                None,
                                frame_rate,
                                Some(progress),
                            )
                        }
                        None => Err("השיר לא נמצא".into()),
                    },
                    ExportTarget::Performance(pid) => match storage::get_performance(&pid) {
                        Some(perf) => {
                            let songs = storage::performance_songs(&perf);
                            let prefix = py::get_str(&perf, "id", "performance").to_string();
                            video::generate_performance_video(
                                &songs,
                                &prefix,
                                Some(&perf),
                                frame_rate,
                                Some(progress),
                            )
                        }
                        None => Err("ההופעה לא נמצאה".into()),
                    },
                };
                let saved_res = res.and_then(|path| {
                    if interactive {
                        match exports::save_export_with_dialog(&path)? {
                            Some(dest) => Ok(Some(dest)),
                            None => Ok(None),
                        }
                    } else {
                        Ok(Some(path))
                    }
                });
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_done.upgrade() else { return };
                    ui.set_export_progress_open(false);
                    match saved_res {
                        Ok(Some(p)) => {
                            ui.set_toast_message(format!("✓ הסרטון נשמר: {}", p.display()).into());
                            ui.set_toast_kind("success".into());
                            ui.set_toast_visible(true);
                        }
                        Ok(None) => {
                            ui.set_toast_message("שמירת הסרטון בוטלה".into());
                            ui.set_toast_kind("info".into());
                            ui.set_toast_visible(true);
                        }
                        Err(e) => {
                            ui.set_toast_message(format!("שגיאה בייצוא סרטון: {}", e).into());
                            ui.set_toast_kind("error".into());
                            ui.set_toast_visible(true);
                        }
                    }
                });
            });
        });
    }
}

// ---------------------------------------------------------------------------
// Video Import & CSV Batch Import Callbacks
// ---------------------------------------------------------------------------

fn wire_import_callbacks(
    ui: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    rt: &Rc<tokio::runtime::Runtime>,
) {
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_open_video_import(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            st.borrow_mut().video_import_file = None;
            ui.set_video_import_title("".into());
            ui.set_video_import_artist("".into());
            ui.set_video_import_url("".into());
            ui.set_video_import_request("".into());
            ui.set_video_import_file_name("".into());
            ui.set_video_import_error("".into());
            ui.set_video_import_progress("".into());
            ui.set_video_import_busy(false);
            ui.set_video_import_open(true);
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_video_import_close(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_video_import_open(false);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_video_import_pick_file(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            if let Some(path) = exports::pick_video_file() {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                st.borrow_mut().video_import_file = Some(path);
                ui.set_video_import_file_name(name.into());
                ui.set_video_import_error("".into());
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_video_import_start_file(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(path) = st.borrow().video_import_file.clone() else {
                return;
            };
            let title = ui.get_video_import_title().to_string();
            let artist = ui.get_video_import_artist().to_string();
            ui.set_video_import_busy(true);
            ui.set_video_import_error("".into());
            ui.set_video_import_progress("בודק פורמט MP4 ושומר בספרייה...".into());
            let ui_done = ui.as_weak();
            std::thread::spawn(move || {
                let res = import_local_video(&path, &title, &artist);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_done.upgrade() else { return };
                    ui.set_video_import_busy(false);
                    match res {
                        Ok(song) => {
                            ui.set_video_import_open(false);
                            ui.invoke_library_search_changed(ui.get_library_search());
                            ui.set_toast_message(
                                format!("✓ הסרטון \"{}\" יובא לספרייה", song.title()).into(),
                            );
                            ui.set_toast_kind("success".into());
                            ui.set_toast_visible(true);
                        }
                        Err(e) => ui.set_video_import_error(e.into()),
                    }
                });
            });
        });
    }
    {
        let ui_w = ui.as_weak();
        let rt_c = Rc::clone(rt);
        ui.on_video_import_start_url(move |url| {
            let Some(ui) = ui_w.upgrade() else { return };
            let title = ui.get_video_import_title().to_string();
            let artist = ui.get_video_import_artist().to_string();
            let url_s = url.to_string();
            ui.set_video_import_busy(true);
            ui.set_video_import_error("".into());
            ui.set_video_import_progress("מוריד סרטון מיוטיוב (עד 1080p)...".into());
            let ui_done = ui.as_weak();
            let handle = rt_c.handle().clone();
            std::thread::spawn(move || {
                let res = handle.block_on(import_youtube_video(&url_s, &title, &artist));
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_done.upgrade() else { return };
                    ui.set_video_import_busy(false);
                    match res {
                        Ok(song) => {
                            ui.set_video_import_open(false);
                            ui.invoke_library_search_changed(ui.get_library_search());
                            ui.set_toast_message(
                                format!("✓ הסרטון \"{}\" יובא מיוטיוב", song.title()).into(),
                            );
                            ui.set_toast_kind("success".into());
                            ui.set_toast_visible(true);
                        }
                        Err(e) => ui.set_video_import_error(e.into()),
                    }
                });
            });
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        let rt_c = Rc::clone(rt);
        ui.on_video_import_start_search(move |req| {
            let Some(ui) = ui_w.upgrade() else { return };
            let title = ui.get_video_import_title().to_string();
            let artist = ui.get_video_import_artist().to_string();
            let req_s = req.to_string();
            st.borrow_mut().pending_search = Some(SearchTarget::VideoImport);
            ui.set_video_import_busy(true);
            ui.set_video_import_error("".into());
            ui.set_video_import_progress("מחפש סרטון קריוקי ביוטיוב...".into());
            let ui_done = ui.as_weak();
            let handle = rt_c.handle().clone();
            std::thread::spawn(move || {
                let res = handle.block_on(karaoke_search::find_karaoke(&title, &artist, &req_s));
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_done.upgrade() else { return };
                    ui.set_video_import_busy(false);
                    match res {
                        Ok(map) => {
                            let picks = parse_search_results(&map);
                            if picks.is_empty() {
                                ui.set_video_import_error("לא נמצאו תוצאות מתאימות ביוטיוב".into());
                            } else {
                                show_search_results(
                                    &ui,
                                    "בחר סרטון קריוקי לייבוא",
                                    "ייבא סרטון",
                                    &picks,
                                );
                            }
                        }
                        Err(e) => ui.set_video_import_error(e.0.into()),
                    }
                });
            });
        });
    }

    // CSV Batch Import
    {
        let ui_w = ui.as_weak();
        ui.on_open_csv_import(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_csv_error_text("".into());
                ui.set_csv_modal_open(true);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_csv_modal_close(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_csv_modal_open(false);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_csv_pick_file(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            if let Some(path) = exports::pick_csv_file() {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                st.borrow_mut().csv_file = Some(path);
                ui.set_csv_file_name(name.into());
                ui.set_csv_error_text("".into());
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        let rt_c = Rc::clone(rt);
        ui.on_csv_start(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(path) = st.borrow().csv_file.clone() else {
                return;
            };
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    ui.set_csv_error_text(format!("לא ניתן לקרוא את הקובץ: {}", e).into());
                    return;
                }
            };
            let rows = match csv_import::parse(&bytes) {
                Ok(r) if !r.is_empty() => r,
                Ok(_) => {
                    ui.set_csv_error_text("לא נמצאו שירים בקובץ ה-CSV".into());
                    return;
                }
                Err(e) => {
                    ui.set_csv_error_text(e.into());
                    return;
                }
            };
            let (prog, cancel) = {
                let st = st.borrow();
                st.csv_cancel.store(false, Ordering::Relaxed);
                (Arc::clone(&st.csv_progress), Arc::clone(&st.csv_cancel))
            };
            ui.set_csv_error_text("".into());
            run_csv_import_job(rows, prog, cancel, rt_c.handle().clone());
        });
    }
    {
        let st = Rc::clone(state);
        ui.on_csv_cancel(move || {
            st.borrow().csv_cancel.store(true, Ordering::Relaxed);
        });
    }
}

fn show_search_results(ui: &AppWindow, title: &str, action: &str, picks: &[SearchPick]) {
    let items: Vec<SearchResultItem> = picks
        .iter()
        .enumerate()
        .map(|(i, p)| SearchResultItem {
            index: i as i32,
            title: p.title.clone().into(),
            channel: p.channel.clone().into(),
            duration: p.duration.clone().into(),
            views: p.views.clone().into(),
            url: p.url.clone().into(),
            is_top: p.is_top,
        })
        .collect();
    ui.set_search_modal_title(title.into());
    ui.set_search_modal_action(action.into());
    ui.set_search_modal_results(ModelRc::new(VecModel::from(items)));
    ui.set_search_modal_open(true);
}

// ---------------------------------------------------------------------------
// Studio Callbacks (Audio, Mic, Vocals, AI, Cut, Word Timing, Theme, Save)
// ---------------------------------------------------------------------------

fn wire_studio_callbacks(
    ui: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    rt: &Rc<tokio::runtime::Runtime>,
) {
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_title_changed(move |v| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.studio.song.title = Some(v.to_string());
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let st = Rc::clone(state);
        ui.on_studio_artist_changed(move |v| {
            st.borrow_mut().studio.song.artist = Some(v.to_string());
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_lyrics_changed(move |raw| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let texts = split_lyrics_into_verses(&raw);
            let updated = reconcile_verses(&st.studio.song.verses, &texts);
            st.studio.song.verses = updated;
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_audio_mode_changed(move |mode| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.studio.audio_mode = mode.to_string();
            st.studio
                .song
                .extra
                .insert("audio_mode".into(), Value::String(mode.to_string()));
            if mode == "singer_only" {
                st.studio.mic.stop();
                if ui.get_studio_singer_pane() == "record" {
                    ui.set_studio_singer_pane("file".into());
                }
            }
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_singer_pane_changed(move |pane| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            if pane == "record" {
                st.studio.mic_devices = list_input_devices();
                let dev_name = st.studio.mic_devices.get(st.studio.mic_index).cloned();
                if let Err(e) = st.studio.mic.start_monitor(dev_name.as_deref()) {
                    ui.set_studio_mic_level_text(e.into());
                }
            } else {
                st.studio.mic.stop();
            }
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_cycle_mic(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.studio.mic_devices = list_input_devices();
            if !st.studio.mic_devices.is_empty() {
                st.studio.mic_index = (st.studio.mic_index + 1) % st.studio.mic_devices.len();
                let dev_name = st.studio.mic_devices.get(st.studio.mic_index).cloned();
                if let Err(e) = st.studio.mic.start_monitor(dev_name.as_deref()) {
                    ui.set_studio_mic_level_text(e.into());
                }
            }
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_toggle_record(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            if st.studio.is_recording {
                finish_studio_recording(&ui, &mut st);
            } else {
                if !st.studio.mic.is_active() {
                    let dev_name = st.studio.mic_devices.get(st.studio.mic_index).cloned();
                    if let Err(e) = st.studio.mic.start_monitor(dev_name.as_deref()) {
                        show_toast(&ui, &mut st, e, "error");
                        return;
                    }
                }
                st.studio.is_recording = true;
                st.studio.recording_trim_seconds = None;
                st.studio.player.seek(0.0);
                st.studio.mic.begin_recording();
                st.studio.player.play();
                ui.set_studio_record_status("● מקליט... שר עם המוזיקה ולחץ עצור בסיום".into());
                sync_studio_ui(&ui, &mut st, false);
            }
        });
    }

    // Karaoke & Singer file pickers
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_pick_karaoke_file(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(path) = exports::pick_audio_file() else {
                return;
            };
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    show_toast(&ui, &mut st.borrow_mut(), e.to_string(), "error");
                    return;
                }
            };
            let ext = path
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
                .unwrap_or_else(|| ".mp3".into());
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "audio".into());
            let mut st = st.borrow_mut();
            match st.studio.player.load_bytes(&bytes, &ext) {
                Ok(dur) => {
                    st.studio.song.duration = Some(py::round_to(dur, 1));
                    st.studio.karaoke_bytes = Some((bytes, ext, name));
                    st.studio.karaoke_from_singer = false;
                    st.studio.cut = AudioCut::default();
                    sync_studio_ui(&ui, &mut st, false);
                    show_toast(&ui, &mut st, "✓ קובץ הקריוקי נטען", "success");
                }
                Err(e) => show_toast(&ui, &mut st, format!("שגיאה בטעינת שמע: {}", e), "error"),
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_pick_singer_file(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(path) = exports::pick_audio_file() else {
                return;
            };
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    show_toast(&ui, &mut st.borrow_mut(), e.to_string(), "error");
                    return;
                }
            };
            let ext = path
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
                .unwrap_or_else(|| ".mp3".into());
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "singer".into());
            let mut st = st.borrow_mut();
            st.studio.singer_bytes = Some((bytes, ext, name));
            st.studio.singer_recorded = false;
            sync_studio_ui(&ui, &mut st, false);
            show_toast(&ui, &mut st, "✓ גרסת הזמר נטענה", "success");
        });
    }

    // YouTube audio download (karaoke & singer)
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        let rt_c = Rc::clone(rt);
        ui.on_studio_download_karaoke_url(move |url| {
            download_youtube_track(&ui_w, &st, &rt_c, url.to_string(), true);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        let rt_c = Rc::clone(rt);
        ui.on_studio_download_singer_url(move |url| {
            download_youtube_track(&ui_w, &st, &rt_c, url.to_string(), false);
        });
    }

    // YouTube search (karaoke & singer)
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        let rt_c = Rc::clone(rt);
        ui.on_studio_search_karaoke(move |req| {
            search_youtube_for_studio(
                &ui_w,
                &st,
                &rt_c,
                req.to_string(),
                SearchTarget::StudioKaraoke,
            );
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        let rt_c = Rc::clone(rt);
        ui.on_studio_search_singer(move |req| {
            search_youtube_for_studio(
                &ui_w,
                &st,
                &rt_c,
                req.to_string(),
                SearchTarget::StudioSinger,
            );
        });
    }

    // Search results modal pick handler (shared by karaoke, singer, and video import!)
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        let rt_c = Rc::clone(rt);
        ui.on_search_modal_pick(move |url| {
            let Some(ui) = ui_w.upgrade() else { return };
            ui.set_search_modal_open(false);
            let target = st.borrow_mut().pending_search.take();
            match target {
                Some(SearchTarget::StudioKaraoke) => {
                    ui.set_studio_karaoke_url(url.clone());
                    download_youtube_track(&ui_w, &st, &rt_c, url.to_string(), true);
                }
                Some(SearchTarget::StudioSinger) => {
                    ui.set_studio_singer_url(url.clone());
                    download_youtube_track(&ui_w, &st, &rt_c, url.to_string(), false);
                }
                Some(SearchTarget::VideoImport) => {
                    ui.set_video_import_url(url.clone());
                    ui.invoke_video_import_start_url(url);
                }
                None => {}
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_search_modal_cancel(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_search_modal_open(false);
                st.borrow_mut().pending_search = None;
            }
        });
    }

    // Local Vocal Removal (htdemucs ONNX)
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        let rt_c = Rc::clone(rt);
        ui.on_studio_remove_vocals(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let singer_source: Option<(Vec<u8>, String)> = {
                let st = st.borrow();
                if let Some((b, ext, _)) = &st.studio.singer_bytes {
                    Some((b.clone(), ext.clone()))
                } else if let Some(p) = st.studio.song.singer_path.as_deref() {
                    std::fs::read(p).ok().map(|b| {
                        let ext = Path::new(p)
                            .extension()
                            .map(|e| format!(".{}", e.to_string_lossy()))
                            .unwrap_or_else(|| ".mp3".into());
                        (b, ext)
                    })
                } else {
                    None
                }
            };
            let Some((bytes, ext)) = singer_source else {
                show_toast(
                    &ui,
                    &mut st.borrow_mut(),
                    "יש לבחור קודם גרסה עם זמר",
                    "error",
                );
                return;
            };

            let progress = Arc::new(Mutex::new((
                0.02f32,
                "בודק מודל הסרת שירה (htdemucs)...".to_string(),
            )));
            st.borrow_mut().studio.vocals_progress = Some(Arc::clone(&progress));
            ui.set_studio_vocals_busy(true);
            ui.set_studio_vocals_progress(0.02);
            ui.set_studio_vocals_status("בודק מודל הסרת שירה...".into());

            let ui_done = ui.as_weak();
            let handle = rt_c.handle().clone();
            let prog_t = Arc::clone(&progress);

            std::thread::spawn(move || {
                let run_res = (|| -> Result<PathBuf, String> {
                    let ready = handle.block_on(vocals::ensure_ready(&|msg, frac| {
                        if let Ok(mut g) = prog_t.lock() {
                            if let Some(f) = frac {
                                g.0 = (f as f32 * 0.08).clamp(0.0, 0.08);
                            }
                            g.1 = msg.to_string();
                        }
                    }))?;
                    if let Ok(mut g) = prog_t.lock() {
                        g.0 = 0.08;
                        g.1 = "מפענח שמע...".into();
                    }
                    let tmp_in = tempfile::Builder::new()
                        .suffix(&ext)
                        .tempfile()
                        .map_err(|e| e.to_string())?;
                    std::fs::write(tmp_in.path(), &bytes).map_err(|e| e.to_string())?;
                    let pcm = audio::decode(tmp_in.path())?;
                    let instrumental = vocals::remove_vocals(&ready, &pcm, &mut |done, total| {
                        if let Ok(mut g) = prog_t.lock() {
                            let frac = if total > 0 {
                                0.1 + 0.85 * (done as f32 / total as f32)
                            } else {
                                0.5
                            };
                            g.0 = frac;
                            g.1 = format!("מסיר שירה... קטע {} מתוך {}", done, total);
                        }
                    })?;
                    if let Ok(mut g) = prog_t.lock() {
                        g.0 = 0.96;
                        g.1 = "מקודד ל-MP3...".into();
                    }
                    let mp3 = audio::encode_mp3(&instrumental, 192)?;
                    let out_path = std::env::temp_dir()
                        .join(format!("singalong_vocals_{}.mp3", py::time_now() as u64));
                    std::fs::write(&out_path, &mp3).map_err(|e| e.to_string())?;
                    Ok(out_path)
                })();

                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_done.upgrade() else { return };
                    ui.set_studio_vocals_busy(false);
                    match run_res {
                        Ok(path) => {
                            if let Ok(mp3) = std::fs::read(&path) {
                                let _ = std::fs::remove_file(&path);
                                // Signal via temporary path stored in studio-karaoke-url? Better:
                                // Use a dedicated thread-local or keep bytes in a global inbox.
                                VOCALS_INBOX
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .replace(mp3);
                                ui.invoke_studio_audio_mode_changed(ui.get_studio_audio_mode());
                            }
                            ui.set_studio_vocals_status("✓ גרסת הקריוקי נוצרה בהצלחה!".into());
                            ui.set_toast_message("✓ השירה הוסרה — גרסת הקריוקי מוכנה".into());
                            ui.set_toast_kind("success".into());
                            ui.set_toast_visible(true);
                        }
                        Err(e) => {
                            ui.set_studio_vocals_status(e.clone().into());
                            ui.set_toast_message(e.into());
                            ui.set_toast_kind("error".into());
                            ui.set_toast_visible(true);
                        }
                    }
                });
            });
        });
    }

    // Check VOCALS_INBOX & DOWNLOAD_INBOX inside audio_mode_changed (lightweight bridge from worker threads)
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_audio_mode_changed(move |mode| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();

            // Drain any finished vocal removal bytes
            if let Some(mp3) = VOCALS_INBOX
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            {
                if let Ok(dur) = st.studio.player.load_bytes(&mp3, ".mp3") {
                    st.studio.song.duration = Some(py::round_to(dur, 1));
                }
                st.studio.karaoke_bytes = Some((mp3, ".mp3".into(), "קריוקי (ללא שירה)".into()));
                st.studio.karaoke_from_singer = true;
                st.studio.vocals_progress = None;
            }
            // Drain any finished YouTube audio download
            if let Some((is_karaoke, mp3, url, title)) = DOWNLOAD_INBOX
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            {
                if is_karaoke {
                    if let Ok(dur) = st.studio.player.load_bytes(&mp3, ".mp3") {
                        st.studio.song.duration = Some(py::round_to(dur, 1));
                    }
                    st.studio.karaoke_bytes = Some((mp3, ".mp3".into(), title));
                    st.studio.karaoke_from_singer = false;
                    st.studio.song.youtube_url = Some(url);
                } else {
                    st.studio.singer_bytes = Some((mp3, ".mp3".into(), title));
                    st.studio.singer_recorded = false;
                    st.studio
                        .song
                        .extra
                        .insert("singer_youtube_url".into(), Value::String(url));
                }
            }
            // Drain AI background PNG
            if let Some(png_bytes) = AI_BG_INBOX.lock().unwrap_or_else(|e| e.into_inner()).take() {
                st.studio.ai_bg_png = Some(png_bytes);
                st.studio.song.theme = Some("ai".into());
                st.studio.bg_cache_key = None;
            }
            // Drain AI automatic timing response
            if let Some(resp) = AI_TIMING_INBOX
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            {
                apply_auto_timing_response(&mut st.studio.song.verses, &resp);
                if let Some(tr) = resp.get("transcript").cloned() {
                    st.studio.transcript = Some(tr);
                }
                let raw = st
                    .studio
                    .song
                    .verses
                    .iter()
                    .map(|v| v.text())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                ui.set_studio_raw_lyrics(raw.into());
            }

            st.studio.audio_mode = mode.to_string();
            st.studio
                .song
                .extra
                .insert("audio_mode".into(), Value::String(mode.to_string()));
            if mode == "singer_only" {
                st.studio.mic.stop();
                if ui.get_studio_singer_pane() == "record" {
                    ui.set_studio_singer_pane("file".into());
                }
            }
            sync_studio_ui(&ui, &mut st, false);
        });
    }

    // Theme, Color Picker, Brightness, AI Background
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_song_theme_changed(move |t| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.studio.song.theme = Some(t.to_string());
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_open_color_picker(move |field| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let resolved = SongTheme::default().for_song(&st.studio.song);
            let (label, cur_hex) = match field.as_str() {
                "bg" => ("צבע רקע", resolved.bg_color),
                "text" => ("צבע מילים", resolved.text_color),
                "title" => ("צבע כותרת", resolved.title_color),
                "accent" => {
                    let is_spot = st.studio.song.theme.as_deref() == Some("spotlight");
                    let lbl = if is_spot {
                        "צבע האור"
                    } else {
                        "צבע הזוהר"
                    };
                    let hex = if is_spot {
                        st.studio.song.light_color.clone()
                    } else {
                        st.studio.song.glow_color.clone()
                    }
                    .filter(|c| is_hex_color(c))
                    .unwrap_or(resolved.title_color);
                    (lbl, hex)
                }
                _ => return,
            };
            st.color_picker_field = Some(field.to_string());
            let (r, g, b) = hex_to_rgb(&cur_hex);
            ui.set_color_modal_label(label.into());
            ui.set_color_modal_r(r as f32);
            ui.set_color_modal_g(g as f32);
            ui.set_color_modal_b(b as f32);
            ui.set_color_modal_hex(cur_hex.to_uppercase().into());
            ui.set_color_modal_preview(slint::Color::from_rgb_u8(r, g, b));
            ui.set_color_modal_open(true);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_brightness_changed(move |val| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.studio.song.stage_brightness = Some((val as f64).round());
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_toggle_text_bg(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            if st.studio.song.text_bg_color.is_some() {
                st.studio.song.text_bg_color = None;
            } else {
                st.studio.song.text_bg_color = Some("#000000".into());
            }
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_reset_colors(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.studio.song.bg_color = None;
            st.studio.song.text_color = None;
            st.studio.song.title_color = None;
            st.studio.song.glow_color = None;
            st.studio.song.light_color = None;
            st.studio.song.text_bg_color = None;
            st.studio.song.stage_brightness = None;
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        let rt_c = Rc::clone(rt);
        ui.on_studio_generate_ai_bg(move |prompt| {
            let Some(ui) = ui_w.upgrade() else { return };
            let (title, artist, lyrics, text_color) = {
                let st = st.borrow();
                let resolved = SongTheme::default().for_song(&st.studio.song);
                let lyr = st
                    .studio
                    .song
                    .verses
                    .iter()
                    .map(|v| v.text())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                (
                    st.studio.song.title().to_string(),
                    st.studio.song.artist().to_string(),
                    lyr,
                    resolved.text_color,
                )
            };
            let prompt_s = prompt.to_string();
            ui.set_studio_ai_bg_busy(true);
            ui.set_studio_ai_bg_status("יוצר תמונת רקע ב-Gemini...".into());
            let ui_done = ui.as_weak();
            let handle = rt_c.handle().clone();
            std::thread::spawn(move || {
                let res = handle.block_on(gemini_background::generate_background(
                    &title,
                    &artist,
                    &lyrics,
                    &prompt_s,
                    &text_color,
                ));
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_done.upgrade() else { return };
                    ui.set_studio_ai_bg_busy(false);
                    match res {
                        Ok(map) => {
                            if let Some(b64) = map.get("png_base64").and_then(Value::as_str) {
                                if let Ok(png) =
                                    base64::engine::general_purpose::STANDARD.decode(b64)
                                {
                                    AI_BG_INBOX
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .replace(png);
                                    ui.invoke_studio_audio_mode_changed(ui.get_studio_audio_mode());
                                }
                            }
                            let cost = map
                                .get("cost")
                                .and_then(|c| c.get("total_cost_usd"))
                                .and_then(Value::as_f64)
                                .map(|c| format!("עלות יצירה: ${:.3}", c))
                                .unwrap_or_else(|| "הרקע נוצר בהצלחה".into());
                            ui.set_studio_ai_bg_status(cost.into());
                            ui.set_toast_message(
                                "✓ רקע AI נוצר — שמור את השיר כדי לשמור אותו".into(),
                            );
                            ui.set_toast_kind("success".into());
                            ui.set_toast_visible(true);
                        }
                        Err(e) => {
                            ui.set_studio_ai_bg_status(e.0.clone().into());
                            ui.set_toast_message(format!("יצירת רקע נכשלה: {}", e.0).into());
                            ui.set_toast_kind("error".into());
                            ui.set_toast_visible(true);
                        }
                    }
                });
            });
        });
    }

    // Transport, Tap-to-Sync, Audio Cut, Verse & Word Controls
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_play_pause(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            if st.studio.player.is_playing() {
                st.studio.player.pause();
            } else {
                st.studio.player.play();
            }
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_restart(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let start = st.studio.cut.from;
            st.studio.player.seek(start);
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_seek(move |t| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.studio.player.seek(t as f64);
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_tap_sync(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let t = py::round_to(st.studio.player.current_time(), 2);
            if let Some(idx) = first_untimed_index(&st.studio.song.verses) {
                if let Some(prev) = idx
                    .checked_sub(1)
                    .and_then(|p| st.studio.song.verses.get_mut(p))
                {
                    if prev.end_time.is_none() {
                        prev.end_time = Some(t);
                    }
                }
                st.studio.song.verses[idx].start_time = Some(t);
                st.studio.song.verses[idx].lines = None;
                sync_studio_ui(&ui, &mut st, false);
            } else {
                show_toast(&ui, &mut st, "כל הבתים כבר מתוזמנים!", "info");
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_cut_start(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let pos = st.studio.player.current_time();
            let dur = st.studio.player.duration();
            match st.studio.cut.cut_start_at(pos, dur) {
                Ok(()) => {
                    let cut = st.studio.cut;
                    st.studio.player.set_range(cut.from, cut.to);
                    sync_studio_ui(&ui, &mut st, false);
                }
                Err(e) => show_toast(&ui, &mut st, e, "error"),
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_cut_end(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let pos = st.studio.player.current_time();
            let dur = st.studio.player.duration();
            match st.studio.cut.cut_end_at(pos, dur) {
                Ok(()) => {
                    let cut = st.studio.cut;
                    st.studio.player.set_range(cut.from, cut.to);
                    sync_studio_ui(&ui, &mut st, false);
                }
                Err(e) => show_toast(&ui, &mut st, e, "error"),
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_cut_clear(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.studio.cut = AudioCut::default();
            st.studio.player.set_range(0.0, None);
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_clear_timings(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            for v in &mut st.studio.song.verses {
                v.start_time = None;
                v.end_time = None;
                v.lines = None;
            }
            st.studio.expanded_verse = None;
            st.studio.selected_word = None;
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_verse_seek(move |idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            if let Some(t) = st
                .studio
                .song
                .verses
                .get(idx as usize)
                .and_then(|v| v.start_time)
            {
                st.studio.player.seek(t);
                sync_studio_ui(&ui, &mut st, false);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_verse_stamp(move |idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let t = py::round_to(st.studio.player.current_time(), 2);
            if let Some(v) = st.studio.song.verses.get_mut(idx as usize) {
                move_verse_start(v, t);
            }
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_verse_nudge(move |idx, delta| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            if let Some(v) = st.studio.song.verses.get_mut(idx as usize) {
                if let Some(cur) = v.start_time {
                    move_verse_start(v, cur + delta as f64);
                }
            }
            sync_studio_ui(&ui, &mut st, false);
        });
    }

    // Word-level fine-tuning drawer
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_verse_toggle_words(move |idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let vi = idx as usize;
            if st.studio.expanded_verse == Some(vi) {
                st.studio.expanded_verse = None;
                st.studio.selected_word = None;
            } else if st.studio.song.verses.get(vi).is_some_and(verse_has_words) {
                st.studio.expanded_verse = Some(vi);
                st.studio.selected_word = Some(0);
            }
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_word_select(move |flat_idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.studio.selected_word = Some(flat_idx.max(0) as usize);
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_word_step(move |delta| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let Some(vi) = st.studio.expanded_verse else {
                return;
            };
            let Some(cur) = st.studio.selected_word else {
                return;
            };
            let count = st
                .studio
                .song
                .verses
                .get(vi)
                .map(|v| flat_words(v).len())
                .unwrap_or(0);
            if count > 0 {
                let next = (cur as i32 + delta).clamp(0, (count - 1) as i32) as usize;
                st.studio.selected_word = Some(next);
                sync_studio_ui(&ui, &mut st, false);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_word_nudge(move |delta| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let (Some(vi), Some(wi)) = (st.studio.expanded_verse, st.studio.selected_word) else {
                return;
            };
            if let Some(verse) = st.studio.song.verses.get_mut(vi) {
                let fw = flat_words(verse);
                if let Some(w) = fw.get(wi) {
                    set_word_start(verse, wi, w.start_time + delta as f64);
                }
            }
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_word_stamp(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let (Some(vi), Some(wi)) = (st.studio.expanded_verse, st.studio.selected_word) else {
                return;
            };
            let t = st.studio.player.current_time();
            if let Some(verse) = st.studio.song.verses.get_mut(vi) {
                let count = flat_words(verse).len();
                set_word_start(verse, wi, t);
                if wi + 1 < count {
                    st.studio.selected_word = Some(wi + 1);
                }
            }
            sync_studio_ui(&ui, &mut st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_word_play_from(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let (Some(vi), Some(wi)) = (st.studio.expanded_verse, st.studio.selected_word) else {
                return;
            };
            if let Some(t) = st
                .studio
                .song
                .verses
                .get(vi)
                .and_then(|v| flat_words(v).get(wi).map(|w| w.start_time))
            {
                st.studio.player.seek((t - 0.1).max(0.0));
                st.studio.player.play();
                sync_studio_ui(&ui, &mut st, false);
            }
        });
    }

    // Reset, Cancel Convert, Save, Export Video
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_reset(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.studio = StudioState::default();
            sync_studio_ui(&ui, &mut st, true);
            show_toast(&ui, &mut st, "האולפן אופס", "info");
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_cancel_convert(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.studio = StudioState::default();
            sync_studio_ui(&ui, &mut st, true);
            ui.set_active_tab("library".into());
            refresh_library(&ui, &st);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_save(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            save_studio_song(&ui, &mut st);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_export_video(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            if st.studio.song.id.is_empty() {
                save_studio_song(&ui, &mut st);
            }
            if st.studio.song.id.is_empty() {
                return;
            }
            let id = st.studio.song.id.clone();
            let title = st.studio.song.title().to_string();
            st.pending_export = Some(ExportTarget::Song(id));
            ui.set_video_modal_title(title.into());
            ui.set_video_modal_open(true);
        });
    }

    // AI Lyrics Search
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        let rt_c = Rc::clone(rt);
        ui.on_studio_ai_lyrics(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let (title, artist) = {
                let st = st.borrow();
                (
                    st.studio.song.title().to_string(),
                    st.studio.song.artist().to_string(),
                )
            };
            ui.set_ai_modal_title("חיפוש מילים (Gemini AI)".into());
            ui.set_ai_modal_busy(true);
            ui.set_ai_modal_is_error(false);
            ui.set_ai_modal_cost("".into());
            ui.set_ai_modal_body(
                format!("מחפש את מילות השיר \"{} — {}\"...", title, artist).into(),
            );
            ui.set_ai_modal_open(true);

            let ui_done = ui.as_weak();
            let handle = rt_c.handle().clone();
            std::thread::spawn(move || {
                let res = handle.block_on(gemini_lyrics::find_lyrics(&title, &artist));
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_done.upgrade() else { return };
                    ui.set_ai_modal_busy(false);
                    match res {
                        Ok(map) => {
                            let lyrics = map
                                .get("lyrics")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            ui.set_studio_raw_lyrics(lyrics.clone().into());
                            ui.invoke_studio_lyrics_changed(lyrics.into());
                            let cost = map
                                .get("cost")
                                .and_then(|c| c.get("total_cost_usd"))
                                .and_then(Value::as_f64)
                                .map(|c| format!("עלות בקשה: ${:.4}", c))
                                .unwrap_or_default();
                            ui.set_ai_modal_cost(cost.into());
                            ui.set_ai_modal_body("✓ המילים נמצאו והועתקו לתיבת המילים!".into());
                        }
                        Err(e) => {
                            ui.set_ai_modal_is_error(true);
                            ui.set_ai_modal_body(format!("חיפוש המילים נכשל: {}", e.0).into());
                        }
                    }
                });
            });
        });
    }

    // Automatic Word Timing (ElevenLabs Scribe v2 + sync + alignment)
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        let rt_c = Rc::clone(rt);
        ui.on_studio_ai_timing(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let (singer_data, karaoke_data, verses_vec, same_timeline, cached_tr) = {
                let st = st.borrow();
                let singer = if let Some((b, ext, _)) = &st.studio.singer_bytes {
                    Some((b.clone(), ext.clone()))
                } else if let Some(p) = st.studio.song.singer_path.as_deref() {
                    std::fs::read(p).ok().map(|b| {
                        let ext = Path::new(p)
                            .extension()
                            .map(|e| format!(".{}", e.to_string_lossy()))
                            .unwrap_or_else(|| ".mp3".into());
                        (b, ext)
                    })
                } else {
                    None
                };
                let karaoke = if let Some((b, ext, _)) = &st.studio.karaoke_bytes {
                    Some((b.clone(), ext.clone()))
                } else if let Some(p) = st.studio.song.audio_path.as_deref() {
                    std::fs::read(p).ok().map(|b| {
                        let ext = Path::new(p)
                            .extension()
                            .map(|e| format!(".{}", e.to_string_lossy()))
                            .unwrap_or_else(|| ".mp3".into());
                        (b, ext)
                    })
                } else {
                    None
                };
                let vs: Vec<String> = st
                    .studio
                    .song
                    .verses
                    .iter()
                    .map(|v| v.text().to_string())
                    .collect();
                let same = st.studio.karaoke_from_singer
                    || st.studio.singer_recorded
                    || st.studio.audio_mode == "singer_only";
                let cached =
                    st.studio
                        .transcript
                        .clone()
                        .map(|value| auto_timing::CachedTranscript {
                            value,
                            allow_legacy_match: true,
                        });
                (singer, karaoke, vs, same, cached)
            };

            let Some((s_bytes, s_ext)) = singer_data else {
                show_toast(
                    &ui,
                    &mut st.borrow_mut(),
                    "יש לטעון גרסה עם זמר לפני תזמון אוטומטי",
                    "error",
                );
                return;
            };
            if verses_vec.is_empty() {
                show_toast(
                    &ui,
                    &mut st.borrow_mut(),
                    "יש להזין מילים לפני תזמון אוטומטי",
                    "error",
                );
                return;
            }

            ui.set_ai_modal_title("תזמון מילים אוטומטי (ElevenLabs Scribe)".into());
            ui.set_ai_modal_busy(true);
            ui.set_ai_modal_is_error(false);
            ui.set_ai_modal_cost("".into());
            ui.set_ai_modal_body("מתמלל את גרסת הזמר, מתאים לקריוקי ומתזמן כל מילה...".into());
            ui.set_ai_modal_open(true);

            let ui_done = ui.as_weak();
            let handle = rt_c.handle().clone();
            std::thread::spawn(move || {
                let res = (|| -> Result<Map<String, Value>, String> {
                    let s_tmp = tempfile::Builder::new()
                        .suffix(&s_ext)
                        .tempfile()
                        .map_err(|e| e.to_string())?;
                    std::fs::write(s_tmp.path(), &s_bytes).map_err(|e| e.to_string())?;
                    let k_tmp = if !same_timeline {
                        if let Some((kb, kext)) = karaoke_data {
                            let f = tempfile::Builder::new()
                                .suffix(&kext)
                                .tempfile()
                                .map_err(|e| e.to_string())?;
                            std::fs::write(f.path(), &kb).map_err(|e| e.to_string())?;
                            Some(f)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    handle.block_on(auto_timing::time_song(
                        s_tmp.path(),
                        k_tmp.as_ref().map(|f| f.path()),
                        &verses_vec,
                        None,
                        cached_tr.as_ref(),
                    ))
                })();

                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_done.upgrade() else { return };
                    ui.set_ai_modal_busy(false);
                    match res {
                        Ok(map) => {
                            let warnings: Vec<String> = map
                                .get("warnings")
                                .and_then(Value::as_array)
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(Value::as_str)
                                        .map(String::from)
                                        .collect()
                                })
                                .unwrap_or_default();
                            let cost = map
                                .get("usage")
                                .and_then(|u| u.get("cost_usd"))
                                .and_then(Value::as_f64)
                                .map(|c| format!("עלות תמלול: ${:.4}", c))
                                .unwrap_or_default();
                            AI_TIMING_INBOX
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .replace(map);
                            ui.invoke_studio_audio_mode_changed(ui.get_studio_audio_mode());
                            ui.set_ai_modal_cost(cost.into());
                            let mut body = "✓ כל המילים והבתים תוזמנו בהצלחה!".to_string();
                            if !warnings.is_empty() {
                                body.push_str("\n\nהערות:\n• ");
                                body.push_str(&warnings.join("\n• "));
                            }
                            ui.set_ai_modal_body(body.into());
                        }
                        Err(e) => {
                            ui.set_ai_modal_is_error(true);
                            ui.set_ai_modal_body(format!("התזמון האוטומטי נכשל:\n{}", e).into());
                        }
                    }
                });
            });
        });
    }

    // Open Transcript Review Dialog
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_studio_review_transcript(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let tr = st
                .studio
                .transcript
                .clone()
                .or_else(|| storage::read_transcript(&st.studio.song.id));
            let Some(tr) = tr else {
                show_toast(&ui, &mut st, "אין תמלול שמור לשיר זה", "info");
                return;
            };
            st.review_entries = build_transcript_review(&st.studio.song.verses, &tr);
            sync_transcript_review_modal(&ui, &st);
            ui.set_tr_modal_open(true);
        });
    }
}

fn finish_studio_recording(ui: &AppWindow, st: &mut AppState) {
    st.studio.is_recording = false;
    st.studio.player.pause();
    match st.studio.mic.finish_recording() {
        Ok((wav, dur)) => {
            let karaoke_dur = st.studio.player.duration();
            if karaoke_dur > dur + 10.0 && dur >= 5.0 {
                st.studio.recording_trim_seconds = Some(py::round_to(dur, 1));
            } else {
                st.studio.recording_trim_seconds = None;
            }
            st.studio.singer_bytes =
                Some((wav, ".wav".into(), format!("הקלטה ({})", format_mm_ss(dur))));
            st.studio.singer_recorded = true;
            ui.set_studio_record_status(format!("✓ הוקלטו {}", format_mm_ss(dur)).into());
            sync_studio_ui(ui, st, false);
            show_toast(ui, st, "✓ ההקלטה נשמרה כגרסת הזמר", "success");
        }
        Err(e) => {
            ui.set_studio_record_status(e.clone().into());
            sync_studio_ui(ui, st, false);
            show_toast(ui, st, e, "error");
        }
    }
}

fn save_studio_song(ui: &AppWindow, st: &mut AppState) {
    if st.studio.song.title().trim().is_empty() {
        show_toast(ui, st, "נא להזין שם שיר לפני השמירה", "error");
        return;
    }

    let mut song = st.studio.song.clone();
    if st.studio.converting_video {
        song.extra
            .insert("convert_from_video".into(), Value::Bool(true));
    }
    if st.studio.singer_recorded {
        song.extra
            .insert("singer_recorded".into(), Value::Bool(true));
    }

    // Handle manual audio cut or recording trim before saving
    let mut audio_override: Option<(Vec<u8>, String)> = st
        .studio
        .karaoke_bytes
        .as_ref()
        .map(|(b, e, _)| (b.clone(), e.clone()));
    let singer_override: Option<(Vec<u8>, String)> = st
        .studio
        .singer_bytes
        .as_ref()
        .map(|(b, e, _)| (b.clone(), e.clone()));

    let cur_dur = st
        .studio
        .player
        .duration()
        .max(song.duration.unwrap_or(0.0));
    let mut backup_full: Option<(Vec<u8>, String)> = None;
    let mut cut_from_shift = 0.0;

    let trim_bounds: Option<(f64, Option<f64>)> = if let Some(trim_to) = st
        .studio
        .recording_trim_seconds
        .filter(|_| ui.get_studio_record_trim_checked())
    {
        Some((0.0, Some(trim_to)))
    } else if st.studio.cut.is_active(cur_dur) {
        Some((st.studio.cut.from, st.studio.cut.to))
    } else {
        None
    };

    if let Some((from, to)) = trim_bounds {
        let src_bytes_and_ext: Option<(Vec<u8>, String)> = audio_override.clone().or_else(|| {
            song.audio_path.as_deref().and_then(|p| {
                let ext = Path::new(p)
                    .extension()
                    .map(|e| format!(".{}", e.to_string_lossy()))
                    .unwrap_or_else(|| ".mp3".into());
                std::fs::read(p).ok().map(|b| (b, ext))
            })
        });
        if let Some((src_bytes, src_ext)) = src_bytes_and_ext {
            if let Ok(tmp) = tempfile::Builder::new().suffix(&src_ext).tempfile() {
                if std::fs::write(tmp.path(), &src_bytes).is_ok() {
                    if let Ok(pcm) = audio::decode(tmp.path()) {
                        if let Some(trimmed) = audio::trim_pcm(&pcm, from, to) {
                            if let Ok(mp3) = audio::encode_mp3(&trimmed, 192) {
                                let new_len = (trimmed.samples.len() / trimmed.channels.max(1))
                                    as f64
                                    / trimmed.rate.max(1) as f64;
                                if !song.has_full_audio.unwrap_or(false) {
                                    backup_full = Some((src_bytes, src_ext));
                                }
                                audio_override = Some((mp3, ".mp3".into()));
                                song.duration = Some(py::round_to(new_len, 1));
                                if from > 0.0 {
                                    cut_from_shift = from;
                                    for v in &mut song.verses {
                                        v.shift_times(from, new_len);
                                    }
                                    let prev_trim = song
                                        .extra
                                        .get("audio_trim_start")
                                        .and_then(Value::as_f64)
                                        .unwrap_or(0.0);
                                    song.extra.insert(
                                        "audio_trim_start".into(),
                                        Value::from(py::round_to(prev_trim + from, 2)),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let audio_arg = audio_override
        .as_ref()
        .map(|(b, e)| (b.as_slice(), e.as_str()));
    let singer_arg = singer_override
        .as_ref()
        .map(|(b, e)| (b.as_slice(), e.as_str()));

    match storage::save_song(song, audio_arg, singer_arg) {
        Ok(saved) => {
            if let Some((fb, fext)) = &backup_full {
                let _ = storage::set_full_audio(&saved.id, Some((fb.as_slice(), fext.as_str())));
            }
            if let Some(png) = &st.studio.ai_bg_png {
                let _ = storage::save_background(&saved.id, png);
            }
            if let Some(tr) = &st.studio.transcript {
                let _ = storage::save_transcript(&saved.id, tr);
            }
            if cut_from_shift > 0.0 {
                let _ = storage::shift_transcript(&saved.id, -cut_from_shift);
            }
            if saved.bpm.is_not_detected() && saved.has_audio.unwrap_or(false) {
                bpm::enqueue(&saved.id);
            }

            // Reload fresh saved state & audio into studio
            let reloaded = storage::get_song(&saved.id).unwrap_or(saved);
            st.studio.song = reloaded.clone();
            st.studio.converting_video = false;
            st.studio.karaoke_bytes = None;
            st.studio.singer_bytes = None;
            st.studio.recording_trim_seconds = None;
            st.studio.cut = AudioCut::default();
            st.studio.player.set_range(0.0, None);
            if let Some(apath) = reloaded.audio_path.as_deref().map(PathBuf::from) {
                st.studio
                    .player
                    .load_file_async(&apath, reloaded.duration.unwrap_or(30.0));
            }
            sync_studio_ui(ui, st, true);
            refresh_library(ui, st);
            show_toast(ui, st, "✓ השיר נשמר בספרייה", "success");
        }
        Err(e) => {
            show_toast(ui, st, format!("שגיאה בשמירה: {}", e), "error");
        }
    }
}

type DownloadResult = (bool, Vec<u8>, String, String);

static VOCALS_INBOX: Mutex<Option<Vec<u8>>> = Mutex::new(None);
static DOWNLOAD_INBOX: Mutex<Option<DownloadResult>> = Mutex::new(None);
static AI_BG_INBOX: Mutex<Option<Vec<u8>>> = Mutex::new(None);
static AI_TIMING_INBOX: Mutex<Option<Map<String, Value>>> = Mutex::new(None);

fn download_youtube_track(
    ui_w: &slint::Weak<AppWindow>,
    st: &Rc<RefCell<AppState>>,
    rt: &Rc<tokio::runtime::Runtime>,
    url: String,
    is_karaoke: bool,
) {
    let Some(ui) = ui_w.upgrade() else { return };
    ui.set_studio_audio_busy(true);
    show_toast(
        &ui,
        &mut st.borrow_mut(),
        "מוריד שמע מיוטיוב וממיר ל-MP3...",
        "info",
    );
    let ui_done = ui_w.clone();
    let handle = rt.handle().clone();
    std::thread::spawn(move || {
        let res = handle.block_on(youtube::download_audio_mp3(&url));
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_done.upgrade() else { return };
            ui.set_studio_audio_busy(false);
            match res {
                Ok((mp3, info)) => {
                    let label = if info.title.is_empty() {
                        "YouTube MP3".into()
                    } else {
                        info.title
                    };
                    DOWNLOAD_INBOX
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .replace((is_karaoke, mp3, url, label));
                    ui.invoke_studio_audio_mode_changed(ui.get_studio_audio_mode());
                    ui.set_toast_message("✓ השמע הורד מיוטיוב בהצלחה".into());
                    ui.set_toast_kind("success".into());
                    ui.set_toast_visible(true);
                }
                Err(e) => {
                    ui.set_toast_message(format!("ההורדה נכשלה: {}", e.0).into());
                    ui.set_toast_kind("error".into());
                    ui.set_toast_visible(true);
                }
            }
        });
    });
}

fn search_youtube_for_studio(
    ui_w: &slint::Weak<AppWindow>,
    st: &Rc<RefCell<AppState>>,
    rt: &Rc<tokio::runtime::Runtime>,
    request: String,
    target: SearchTarget,
) {
    let Some(ui) = ui_w.upgrade() else { return };
    let (title, artist) = {
        let mut st = st.borrow_mut();
        st.pending_search = Some(target);
        (
            st.studio.song.title().to_string(),
            st.studio.song.artist().to_string(),
        )
    };
    ui.set_studio_audio_busy(true);
    show_toast(&ui, &mut st.borrow_mut(), "מחפש ביוטיוב...", "info");
    let ui_done = ui_w.clone();
    let handle = rt.handle().clone();
    std::thread::spawn(move || {
        let res = match target {
            SearchTarget::StudioSinger => {
                handle.block_on(karaoke_search::find_singer(&title, &artist, &request))
            }
            _ => handle.block_on(karaoke_search::find_karaoke(&title, &artist, &request)),
        };
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_done.upgrade() else { return };
            ui.set_studio_audio_busy(false);
            match res {
                Ok(map) => {
                    let picks = parse_search_results(&map);
                    if picks.is_empty() {
                        ui.set_toast_message("לא נמצאו תוצאות מתאימות ביוטיוב".into());
                        ui.set_toast_kind("error".into());
                        ui.set_toast_visible(true);
                    } else {
                        let modal_title = if target == SearchTarget::StudioSinger {
                            "תוצאות חיפוש — גרסה עם זמר"
                        } else {
                            "תוצאות חיפוש — גרסת קריוקי"
                        };
                        show_search_results(&ui, modal_title, "הורד MP3", &picks);
                    }
                }
                Err(e) => {
                    ui.set_toast_message(format!("החיפוש נכשל: {}", e.0).into());
                    ui.set_toast_kind("error".into());
                    ui.set_toast_visible(true);
                }
            }
        });
    });
}

// ---------------------------------------------------------------------------
// Setlist Callbacks
// ---------------------------------------------------------------------------

fn wire_setlist_callbacks(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_perf_search_changed(move |q| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.setlist.perf_search = q.to_string();
            refresh_performances_list(&ui, &st);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_new_performance(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.setlist = SetlistState {
                editor_open: true,
                title: "הופעה חדשה".into(),
                ..SetlistState::default()
            };
            ui.set_perf_save_status("".into());
            sync_setlist_editor(&ui, &st, true);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_open_performance(move |id| {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(perf) = storage::get_performance(&id) else {
                return;
            };
            let mut st = st.borrow_mut();
            let song_ids = perf
                .get("song_ids")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            st.setlist = SetlistState {
                editor_open: true,
                perf_id: id.to_string(),
                title: py::get_str(&perf, "title", "").to_string(),
                date: py::get_str(&perf, "date", "").to_string(),
                song_ids,
                perf_search: st.setlist.perf_search.clone(),
                available_search: String::new(),
            };
            ui.set_perf_save_status("".into());
            sync_setlist_editor(&ui, &st, true);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_back_to_performances(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            persist_setlist(&ui, &mut st);
            st.setlist.editor_open = false;
            ui.set_setlist_editor_open(false);
            refresh_performances_list(&ui, &st);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_delete_performance(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            if !st.setlist.perf_id.is_empty() && storage::delete_performance(&st.setlist.perf_id) {
                st.setlist.editor_open = false;
                st.setlist.perf_id.clear();
                ui.set_setlist_editor_open(false);
                refresh_performances_list(&ui, &st);
                show_toast(&ui, &mut st, "ההופעה נמחקה", "success");
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_perf_title_changed(move |v| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.setlist.title = v.to_string();
            persist_setlist(&ui, &mut st);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_perf_date_changed(move |v| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.setlist.date = v.to_string();
            persist_setlist(&ui, &mut st);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_available_search_changed(move |q| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.setlist.available_search = q.to_string();
            sync_setlist_editor(&ui, &st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_add_song_to_queue(move |id| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.setlist.song_ids.push(id.to_string());
            persist_setlist(&ui, &mut st);
            sync_setlist_editor(&ui, &st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_remove_song_from_queue(move |idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let i = idx as usize;
            if i < st.setlist.song_ids.len() {
                st.setlist.song_ids.remove(i);
                persist_setlist(&ui, &mut st);
                sync_setlist_editor(&ui, &st, false);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_move_song_up(move |idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let i = idx as usize;
            if i > 0 && i < st.setlist.song_ids.len() {
                st.setlist.song_ids.swap(i - 1, i);
                persist_setlist(&ui, &mut st);
                sync_setlist_editor(&ui, &st, false);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_move_song_down(move |idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let i = idx as usize;
            if i + 1 < st.setlist.song_ids.len() {
                st.setlist.song_ids.swap(i, i + 1);
                persist_setlist(&ui, &mut st);
                sync_setlist_editor(&ui, &st, false);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_clear_queue(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.setlist.song_ids.clear();
            persist_setlist(&ui, &mut st);
            sync_setlist_editor(&ui, &st, false);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_order_by_bpm(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let bpms: HashMap<String, f64> = storage::list_songs(None)
                .into_iter()
                .filter_map(|s| s.bpm.value().map(|b| (s.id, b)))
                .collect();
            st.setlist.song_ids.sort_by(|a, b| {
                let ba = bpms.get(a).copied().unwrap_or(f64::INFINITY);
                let bb = bpms.get(b).copied().unwrap_or(f64::INFINITY);
                ba.partial_cmp(&bb).unwrap_or(std::cmp::Ordering::Equal)
            });
            persist_setlist(&ui, &mut st);
            sync_setlist_editor(&ui, &st, false);
            show_toast(&ui, &mut st, "השירים סודרו לפי BPM (מהאיטי למהיר)", "info");
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_launch_stage(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let songs: Vec<crate::song::Song> = st
                .setlist
                .song_ids
                .iter()
                .filter_map(|id| storage::get_song(id))
                .collect();
            if songs.is_empty() {
                return;
            }
            st.studio.player.pause();
            st.stage = StageState {
                open: true,
                songs,
                song_index: 0,
                verse_index: 0,
                auto_sync: true,
                ..StageState::default()
            };
            load_stage_song_media(&mut st, true);
            sync_stage_ui(&ui, &mut st);
            if st.interactive_dialogs {
                ui.window().set_fullscreen(true);
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Live Stage & Quick Preview Callbacks
// ---------------------------------------------------------------------------

fn wire_stage_and_preview_callbacks(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_stage_close(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.stage.open = false;
            st.stage.player.clear();
            st.stage.video.stop();
            sync_stage_ui(&ui, &mut st);
            if st.interactive_dialogs {
                ui.window().set_fullscreen(false);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_stage_play_pause(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            if st.stage.player.is_playing() {
                st.stage.player.pause();
            } else {
                st.stage.player.play();
            }
            sync_stage_ui(&ui, &mut st);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_stage_restart(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.stage.player.seek(0.0);
            st.stage.video.set_time(0.0, true);
            st.stage.verse_index = 0;
            sync_stage_ui(&ui, &mut st);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_stage_prev_song(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            if st.stage.song_index > 0 {
                st.stage.song_index -= 1;
                st.stage.verse_index = 0;
                load_stage_song_media(&mut st, true);
                sync_stage_ui(&ui, &mut st);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_stage_next_song(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            if st.stage.song_index + 1 < st.stage.songs.len() {
                st.stage.song_index += 1;
                st.stage.verse_index = 0;
                load_stage_song_media(&mut st, true);
                sync_stage_ui(&ui, &mut st);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_stage_prev_verse(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.stage.auto_sync = false;
            st.stage.verse_index = st.stage.verse_index.saturating_sub(1);
            sync_stage_ui(&ui, &mut st);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_stage_next_verse(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.stage.auto_sync = false;
            let max_v = st
                .stage
                .songs
                .get(st.stage.song_index)
                .map(|s| s.verses.len().saturating_sub(1))
                .unwrap_or(0);
            st.stage.verse_index = (st.stage.verse_index + 1).min(max_v);
            sync_stage_ui(&ui, &mut st);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_stage_seek(move |t| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.stage.player.seek(t as f64);
            st.stage.video.set_time(t as f64, true);
            sync_stage_ui(&ui, &mut st);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_stage_toggle_auto_sync(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.stage.auto_sync = !st.stage.auto_sync;
            sync_stage_ui(&ui, &mut st);
        });
    }

    // Quick Preview Modal
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_preview_modal_close(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.preview.open = false;
            st.preview.player.clear();
            st.preview.video.stop();
            sync_preview_modal(&ui, &mut st);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_preview_modal_play_pause(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            if st.preview.player.is_playing() {
                st.preview.player.pause();
            } else {
                st.preview.player.play();
            }
            sync_preview_modal(&ui, &mut st);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_preview_modal_seek(move |t| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            st.preview.player.seek(t as f64);
            st.preview.video.set_time(t as f64, true);
            sync_preview_modal(&ui, &mut st);
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_preview_modal_fullscreen(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let Some(song) = st.preview.song.take() else {
                return;
            };
            // Transfer live audio stream, video decoder, and rendered backdrop directly
            // into Live Stage so fullscreen opens instantaneously with zero audio hiccup.
            let player = std::mem::take(&mut st.preview.player);
            let video = std::mem::take(&mut st.preview.video);
            let cached_bg = st.preview.cached_bg.take();
            st.preview.open = false;
            sync_preview_modal(&ui, &mut st);

            let resolved = SongTheme::default().for_song(&song);
            let bg_id = format!(
                "{}:{}",
                song.id,
                crate::background::cache_key(&song, &resolved).unwrap_or_default()
            );
            st.stage.player.clear();
            st.stage.video.stop();
            st.stage = StageState {
                open: true,
                songs: vec![song],
                song_index: 0,
                verse_index: 0,
                auto_sync: true,
                player,
                video,
                cached_bg_song_id: Some(bg_id),
                cached_bg,
            };
            sync_stage_ui(&ui, &mut st);
            if st.interactive_dialogs {
                ui.window().set_fullscreen(true);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_preview_modal_export_pptx(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let id = st.borrow().preview.song.as_ref().map(|s| s.id.clone());
            if let Some(id) = id {
                ui.invoke_preview_modal_close();
                ui.invoke_request_export_song_pptx(id.into());
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_preview_modal_export_video(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let id = st.borrow().preview.song.as_ref().map(|s| s.id.clone());
            if let Some(id) = id {
                ui.invoke_preview_modal_close();
                ui.invoke_request_export_song_video(id.into());
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Modal Callbacks (BPM, Color Picker, Transcript Review, AI Dialog, Update)
// ---------------------------------------------------------------------------

fn wire_modal_callbacks(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    // BPM Modal
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_bpm_modal_cancel(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_bpm_modal_open(false);
                st.borrow_mut().bpm_edit_song_id = None;
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_bpm_modal_save(move |val| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let Some(id) = st.bpm_edit_song_id.clone() else {
                return;
            };
            match val.trim().parse::<f64>() {
                Ok(b) if (30.0..=300.0).contains(&b) => {
                    let _ = storage::set_bpm(&id, Some(b));
                    ui.set_bpm_modal_open(false);
                    st.bpm_edit_song_id = None;
                    refresh_library(&ui, &st);
                    show_toast(
                        &ui,
                        &mut st,
                        format!("הקצב עודכן ל-{} BPM", b.round() as i64),
                        "success",
                    );
                }
                _ => show_toast(&ui, &mut st, "יש להזין מספר בין 30 ל-300", "error"),
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_bpm_modal_clear(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            if let Some(id) = st.bpm_edit_song_id.take() {
                let _ = storage::set_bpm(&id, None);
                ui.set_bpm_modal_open(false);
                refresh_library(&ui, &st);
                show_toast(&ui, &mut st, "הקצב נוקה", "info");
            }
        });
    }

    // Visual Color Picker Modal
    {
        let ui_w = ui.as_weak();
        ui.on_color_modal_rgb_changed(move |r, g, b| {
            let Some(ui) = ui_w.upgrade() else { return };
            let (ru, gu, bu) = (r.round() as u8, g.round() as u8, b.round() as u8);
            ui.set_color_modal_r(r);
            ui.set_color_modal_g(g);
            ui.set_color_modal_b(b);
            ui.set_color_modal_hex(rgb_to_hex(ru, gu, bu).into());
            ui.set_color_modal_preview(slint::Color::from_rgb_u8(ru, gu, bu));
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_color_modal_hex_changed(move |h| {
            let Some(ui) = ui_w.upgrade() else { return };
            let trimmed = h.trim();
            if is_hex_color(trimmed) {
                let (r, g, b) = hex_to_rgb(trimmed);
                ui.set_color_modal_r(r as f32);
                ui.set_color_modal_g(g as f32);
                ui.set_color_modal_b(b as f32);
                ui.set_color_modal_preview(slint::Color::from_rgb_u8(r, g, b));
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_color_modal_preset(move |hex| {
            let Some(ui) = ui_w.upgrade() else { return };
            let (r, g, b) = hex_to_rgb(&hex);
            ui.set_color_modal_r(r as f32);
            ui.set_color_modal_g(g as f32);
            ui.set_color_modal_b(b as f32);
            ui.set_color_modal_hex(hex);
            ui.set_color_modal_preview(slint::Color::from_rgb_u8(r, g, b));
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_color_modal_cancel(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_color_modal_open(false);
                st.borrow_mut().color_picker_field = None;
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_color_modal_confirm(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let hex = ui.get_color_modal_hex().trim().to_uppercase();
            ui.set_color_modal_open(false);
            if !is_hex_color(&hex) {
                return;
            }
            let mut st = st.borrow_mut();
            let Some(field) = st.color_picker_field.take() else {
                return;
            };
            match field.as_str() {
                "bg" => st.studio.song.bg_color = Some(hex),
                "text" => st.studio.song.text_color = Some(hex),
                "title" => st.studio.song.title_color = Some(hex),
                "accent" => {
                    if st.studio.song.theme.as_deref() == Some("spotlight") {
                        st.studio.song.light_color = Some(hex);
                    } else {
                        st.studio.song.glow_color = Some(hex);
                    }
                }
                _ => {}
            }
            sync_studio_ui(&ui, &mut st, false);
        });
    }

    // Transcript Review Modal
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_tr_use_heard(move |idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            if let Some(e) = st.review_entries.get_mut(idx as usize) {
                if !e.heard.is_empty() {
                    e.edited = e.heard.clone();
                    e.matched = true;
                }
            }
            sync_transcript_review_modal(&ui, &st);
        });
    }
    {
        let st = Rc::clone(state);
        ui.on_tr_edit_word(move |idx, text| {
            let mut st = st.borrow_mut();
            if let Some(e) = st.review_entries.get_mut(idx as usize) {
                e.edited = text.to_string();
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_tr_accept_all(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            for e in &mut st.review_entries {
                if !e.matched && !e.heard.is_empty() {
                    e.edited = e.heard.clone();
                    e.matched = true;
                }
            }
            sync_transcript_review_modal(&ui, &st);
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_tr_cancel(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_tr_modal_open(false);
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_tr_apply(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut st = st.borrow_mut();
            let entries = st.review_entries.clone();
            apply_transcript_review(&mut st.studio.song.verses, &entries);
            ui.set_tr_modal_open(false);
            sync_studio_ui(&ui, &mut st, true);
            show_toast(&ui, &mut st, "✓ תיקוני התמלול הוחלו על השיר", "success");
        });
    }

    // AI Dialog Modal
    {
        let ui_w = ui.as_weak();
        ui.on_ai_modal_close(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_ai_modal_open(false);
            }
        });
    }

    // Update Modal
    {
        let ui_w = ui.as_weak();
        let st = Rc::clone(state);
        ui.on_update_dismiss(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_update_modal_open(false);
                st.borrow_mut().update_dismissed = true;
            }
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_update_install(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            ui.set_update_installing(true);
            ui.set_update_error_text("".into());
            update::start_install();
        });
    }
}

// ---------------------------------------------------------------------------
// Automated Screenshot Tour (`--screenshot <dir>`)
// ---------------------------------------------------------------------------

fn save_snapshot(ui: &AppWindow, path: &Path) -> Result<(), String> {
    let buffer = ui
        .window()
        .take_snapshot()
        .map_err(|e| format!("take_snapshot failed: {:?}", e))?;
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(
        std::io::BufWriter::new(file),
        buffer.width(),
        buffer.height(),
    );
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer
        .write_image_data(buffer.as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn start_screenshot_tour(
    timer: &Timer,
    ui: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    out_dir: PathBuf,
) {
    let _ = std::fs::create_dir_all(&out_dir);
    let ui_w = ui.as_weak();
    let st = Rc::clone(state);
    let step = Rc::new(RefCell::new(0usize));
    timer.start(TimerMode::Repeated, Duration::from_millis(450), move || {
        let Some(ui) = ui_w.upgrade() else { return };
        let mut step_num = step.borrow_mut();
        match *step_num {
            0 => {
                let st = st.borrow();
                refresh_library(&ui, &st);
            }
            1 => {
                let _ = save_snapshot(&ui, &out_dir.join("01_library_original.png"));
                ui.set_theme_mode("light".into());
            }
            2 => {
                let _ = save_snapshot(&ui, &out_dir.join("02_library_light.png"));
                ui.set_theme_mode("original".into());
                ui.invoke_edit_song("od-lo-tamu".into());
                ui.invoke_studio_song_theme_changed("aurora".into());
                ui.invoke_studio_seek(9.0);
            }
            3 => {
                let _ = save_snapshot(&ui, &out_dir.join("03_studio_full.png"));
                ui.invoke_studio_open_color_picker("accent".into());
            }
            4 => {
                let _ = save_snapshot(&ui, &out_dir.join("04_color_picker.png"));
                ui.invoke_color_modal_cancel();
                ui.invoke_switch_tab("setlist".into());
                ui.invoke_open_performance("opening-gala".into());
            }
            5 => {
                let _ = save_snapshot(&ui, &out_dir.join("05_setlist_editor.png"));
                ui.invoke_switch_tab("library".into());
                ui.invoke_open_video_import();
            }
            6 => {
                let _ = save_snapshot(&ui, &out_dir.join("06_video_import_modal.png"));
                ui.invoke_video_import_close();
                ui.invoke_stage_song("od-lo-tamu".into());
                ui.invoke_stage_play_pause();
                {
                    let mut st = st.borrow_mut();
                    if let Some(v) = st.stage.songs.first_mut().and_then(|s| s.verses.get_mut(2)) {
                        use crate::song::{Line, Word};
                        let mk = |t: &str, s: f64, e: f64| Word {
                            text: Some(t.into()),
                            start_time: Some(s),
                            end_time: Some(e),
                            ..Word::default()
                        };
                        v.lines = Some(vec![
                            Line {
                                text: Some("עוד לא תמו כל פלאייך".into()),
                                start_time: Some(15.0),
                                end_time: Some(17.5),
                                words: Some(vec![
                                    mk("עוד", 15.0, 15.4),
                                    mk("לא", 15.4, 15.7),
                                    mk("תמו", 15.7, 16.3),
                                    mk("כל", 16.3, 16.7),
                                    mk("פלאייך", 16.7, 17.5),
                                ]),
                                ..Line::default()
                            },
                            Line {
                                text: Some("עוד נושק אותו הים".into()),
                                start_time: Some(17.6),
                                end_time: Some(19.5),
                                words: Some(vec![
                                    mk("עוד", 17.6, 18.0),
                                    mk("נושק", 18.0, 18.5),
                                    mk("אותו", 18.5, 19.0),
                                    mk("הים", 19.0, 19.5),
                                ]),
                                ..Line::default()
                            },
                        ]);
                    }
                }
                ui.invoke_stage_seek(16.0);
            }
            7 => {
                let _ = save_snapshot(&ui, &out_dir.join("07_live_stage.png"));
                let _ = slint::quit_event_loop();
            }
            _ => {}
        }
        *step_num += 1;
    });
}
