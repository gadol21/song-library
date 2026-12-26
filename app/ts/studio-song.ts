// The song in the studio as a whole: autosaving it as it is edited, opening a saved one, starting a new one.
import { errorDetail } from "./api.ts";
import { clearStudioArtistSuggestions } from "./artist-picker.ts";
import { DEFAULT_TEXT_BG_COLOR, defaultSongColors, validBrightness, validHex } from "./colors.ts";
import { $ } from "./dom.ts";
import { switchTab } from "./navigation.ts";
import { defaultPitchSegments, hasPitchShift, pitchSegmentsFromSong, songPitchPayload } from "./pitch.ts";
import { songLyricsDisplay } from "./scroll-lyrics.ts";
import { canAutosaveSong, fallbackTitle, recordingTrimAction, songDurationForSave } from "./song-autosave.ts";
import { isVideoSong, songTheme } from "./songs.ts";
import { app, studio } from "./state.ts";
import type { StudioBackground, TabId } from "./state.ts";
import { clearPendingHidaImages, renderStudioHidot } from "./studio-hidot.ts";
import { clearTimingVersions, updateAiLyricsButton } from "./studio-ai.ts";
import {
  loadStudioAudioForSong,
  loadStudioAudioFromUrl,
  resetStudioAudioPlayer,
  showSourceTab,
  studioHasKaraoke,
  studioHasPlayableAudio,
  studioHasSinger,
  studioPlaysSinger,
  updateAudioUi,
} from "./studio-audio.ts";
import { clearCut, cutToSave } from "./studio-cut.ts";
import { openStudioDrawer, syncInitialStudioDrawer, updateStudioRailForVideoMode, updateStudioRailStatus } from "./studio-drawer.ts";
import { ensureStudioBackgroundCached, rememberSavedStudioBackground, resetStudioHistory } from "./studio-history.ts";
import { cancelPendingPitchTimer, closeClipPopover, flushPendingPitch, resetPitchState, syncAppliedPitchProfile, updatePitchUi } from "./studio-pitch.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { reloadRecordingPreviewFromServer, resetRecordingUi } from "./studio-recording.ts";
import { clearStudioReviewBanner, refreshStudioReviewBanner } from "./studio-review-banner.ts";
import { cancelAutoBackground, updateSongThemeUi } from "./studio-theme.ts";
import { renderVersesList, resetTimelineZoom } from "./studio-verses.ts";
import { syncFilePicker } from "./studio.ts";
import { noteAutosaveError, noteStudioDirty, resetStudioSessionTelemetry } from "./telemetry.ts";
import { waitForMediaReady } from "./timeline.ts";
import { showToast } from "./toast.ts";
import { refreshForcedAlignmentReview } from "./forced-alignment-review-dialog.ts";
import { refreshTranscriptReview } from "./transcript-review-dialog.ts";
import type { ColorKey, Song, SongSavePayload } from "./types.ts";
import { cancelPendingVerseSync, forgetRemovedVerses, syncVersesFromLyrics } from "./verse-sync.ts";
import { firstUntimedVerseIndex, isVerseTimed } from "./verses.ts";
import { convertVideoSong, updateConvertBanner } from "./video-import.ts";

const COLOR_KEYS: ColorKey[] = ["bg_color", "text_color", "title_color", "glow_color", "light_color"];

const AUTOSAVE_DEBOUNCE_MS = 600;
const AUTOSAVE_MAX_WAIT_MS = 4000;

type SongSaveStatus = "new" | "pending" | "saved" | "error" | "converting";

let studioSessionId = 0;
let songSaveTimer: ReturnType<typeof setTimeout> | undefined;
let songMaxWaitTimer: ReturnType<typeof setTimeout> | undefined;
let songDirty = false;
let songSaveChain: Promise<Song | null> = Promise.resolve(null);
let deferredBgCacheAbort: AbortController | null = null;

function cancelDeferredBackgroundCache(): void {
  if (deferredBgCacheAbort) {
    deferredBgCacheAbort.abort();
    deferredBgCacheAbort = null;
  }
}

/** Defers undo-caching the song's background image until <audio> is ready and the main thread is idle */
function scheduleDeferredBackgroundCache(bg: StudioBackground, media: HTMLMediaElement | null): void {
  cancelDeferredBackgroundCache();
  const controller = new AbortController();
  deferredBgCacheAbort = controller;
  const sid = studioSessionId;

  void (async () => {
    const ready = await waitForMediaReady(media, controller.signal);
    if (!ready || controller.signal.aborted || sid !== studioSessionId || studio.background !== bg) return;

    const run = () => {
      if (controller.signal.aborted || sid !== studioSessionId || studio.background !== bg) return;
      if (deferredBgCacheAbort === controller) deferredBgCacheAbort = null;
      void ensureStudioBackgroundCached(bg, { lowPriority: true });
    };

    if (typeof window.requestIdleCallback === "function") {
      const idleId = window.requestIdleCallback(run, { timeout: 2000 });
      controller.signal.addEventListener("abort", () => window.cancelIdleCallback?.(idleId), { once: true });
    } else {
      const timerId = setTimeout(run, 150);
      controller.signal.addEventListener("abort", () => clearTimeout(timerId), { once: true });
    }
  })();
}

export function setSongSaveStatus(state: SongSaveStatus): void {
  const el = document.getElementById("studio-save-status");
  if (!el) return;
  const texts: Record<SongSaveStatus, string> = {
    new: "שיר חדש · יישמר אוטומטית",
    pending: "שומר...",
    saved: "נשמר אוטומטית",
    error: "השמירה נכשלה, ננסה שוב בשינוי הבא",
    converting: "המרת סרטון · תישמר בלחיצה על שמור",
  };
  el.textContent = texts[state] || "";
  el.classList.toggle("error", state === "error");
}

function clearSaveTimers(): void {
  clearTimeout(songSaveTimer);
  clearTimeout(songMaxWaitTimer);
  songSaveTimer = undefined;
  songMaxWaitTimer = undefined;
}

/** Cancels any pending debounced autosave (used when resetting the studio) */
export function cancelPendingSongSave(): void {
  clearSaveTimers();
  songDirty = false;
}

/** Updates the Studio layout for simplified imported-video editing vs. full timed-song editing. */
export function updateVideoSongStudioMode(): void {
  const vm = studio.videoSongMode;
  $("studio-regular-sections").hidden = vm;
  $("studio-stage-workspace").hidden = vm;
  $("studio-right-panel").hidden = vm;
  $("studio-video-panel").hidden = !vm;
  updateStudioRailForVideoMode();
  const preview = $("studio-video-preview");
  if (vm && studio.song?.id) {
    const src = `/api/songs/${encodeURIComponent(studio.song.id)}/video?v=${Math.floor(studio.song.updated_at || 0)}`;
    if (!preview.src.endsWith(src)) {
      preview.src = src;
    }
  } else {
    preview.pause();
    preview.removeAttribute("src");
    preview.load();
  }
  updatePitchUi();
}

export function setupVideoSongStudioConvert(): void {
  $("btn-video-to-convert").addEventListener("click", () => {
    if (studio.song && studio.videoSongMode) {
      void convertVideoSong(studio.song);
    }
  });
}

function isSongSaveable(): boolean {
  if (studio.videoSongMode) return !!studio.song;
  return canAutosaveSong({
    convertingVideoSong: studio.convertingVideoSong,
    hasExistingSong: !!studio.song,
    hasLyrics: studio.verses.length > 0 || !!$("song-raw-lyrics").value.trim(),
    hasKaraoke: studioHasKaraoke(),
    hasSinger: studioHasSinger(),
    hasBackground: !!studio.background,
  });
}

/**
 * Marks the song in the studio as modified and schedules an automatic save.
 * Pass `immediate = true` after major milestones (recording finished, audio loaded, AI timing/lyrics/background)
 * so the work hits disk right away.
 */
export function scheduleSongSave(immediate = false): void {
  if (studio.convertingVideoSong) {
    setSongSaveStatus("converting");
    return;
  }
  songDirty = true;
  noteStudioDirty();
  if (immediate) {
    if (isSongSaveable()) setSongSaveStatus("pending");
    void flushSongSave();
    return;
  }
  if (isSongSaveable()) setSongSaveStatus("pending");
  clearTimeout(songSaveTimer);
  songSaveTimer = setTimeout(() => void flushSongSave(), AUTOSAVE_DEBOUNCE_MS);
  if (!songMaxWaitTimer) {
    songMaxWaitTimer = setTimeout(() => void flushSongSave(), AUTOSAVE_MAX_WAIT_MS);
  }
}

/** Flushes any pending autosave now; resolves once every queued save has finished */
export function flushSongSave(): Promise<Song | null> {
  clearSaveTimers();
  if (songDirty && !studio.convertingVideoSong) {
    songDirty = false;
    const sid = studioSessionId;
    songSaveChain = songSaveChain.then(() => persistSong(sid, { interactive: false, applyCut: false, validate: false }));
  }
  return songSaveChain;
}

/** Saves the current song immediately through the autosave chain and resolves to the saved song (or null on failure) */
export function saveSongNow(): Promise<Song | null> {
  if (studio.convertingVideoSong) {
    setSongSaveStatus("converting");
    return Promise.resolve(null);
  }
  songDirty = true;
  noteStudioDirty();
  if (isSongSaveable()) setSongSaveStatus("pending");
  return flushSongSave();
}

/** Checks that the song is complete for explicit save / export; says what is wrong (and returns false) when it is not */
function songIsReadyToSave(title: string): boolean {
  if (!title) {
    showToast("נא להזין שם שיר", "error");
    $("song-title").focus();
    return false;
  }
  if (studio.videoSongMode) return true;
  if (studio.verses.length === 0) {
    openStudioDrawer("lyrics");
    showToast("נא לפצל את המילים לבתים", "error");
    return false;
  }
  if (studio.theme === "ai" && !studio.background) {
    openStudioDrawer("theme");
    showToast("בחרת רקע AI. צור רקע, או בחר עיצוב אחר.", "error");
    return false;
  }
  if (studio.audioMode === "singer_only" && studioHasSinger() && !studioHasKaraoke()) {
    openStudioDrawer("audio");
    showToast('יש לך גרסת זמר אבל עוד לא נוצרה גרסת קריוקי. לחץ "הסר שירה" במגירת השמע.', "error");
    return false;
  }
  if (studio.audioMode === "singer_only" && studio.karaokeStale) {
    openStudioDrawer("audio");
    showToast('גרסת הקריוקי נוצרה מהקלטה קודמת. לחץ "הסר שירה מחדש" לפני השמירה.', "error");
    return false;
  }
  return true;
}

/** The song as the studio sends it (what is left undefined is not sent) */
function songToSave(title: string, artist: string, newDuration: number | null): SongSavePayload {
  const pitchFields = songPitchPayload(studio.pitchSegments);
  if (studio.videoSongMode && studio.song) {
    return {
      id: studio.song.id,
      title,
      artist,
      source: "video",
      duration: studio.song.duration,
      youtube_url: studio.song.youtube_url || undefined,
      ...pitchFields,
      verses: [],
      hidot: studio.hidot,
    };
  }
  return {
    id: studio.song ? studio.song.id : undefined,
    title,
    artist,
    theme: studio.theme,
    bg_color: studio.colors.bg_color || undefined,
    text_color: studio.colors.text_color || undefined,
    title_color: studio.colors.title_color || undefined,
    text_bg_color: studio.textBg || undefined,
    glow_color: studio.theme === "aurora" ? studio.colors.glow_color || undefined : undefined,
    light_color: studio.theme === "spotlight" ? studio.colors.light_color || undefined : undefined,
    stage_brightness: studio.theme === "spotlight" && studio.brightness !== null ? studio.brightness : undefined,
    background_text_color: studio.background && studio.background.textColor ? studio.background.textColor : undefined,
    lyrics_display: studio.lyricsDisplay === "verse" ? "verse" : undefined,
    theme_prompt: $("theme-prompt").value.trim() || undefined,
    youtube_url: studio.youtubeUrl || undefined,
    singer_youtube_url: studio.singerUrl || undefined,
    audio_mode: studio.audioMode,
    karaoke_from_singer: studio.karaokeDerived || undefined,
    singer_recorded: (studio.singerRecorded && !studio.recordingStale) || undefined,
    convert_from_video: studio.convertingVideoSong || undefined,
    ...pitchFields,
    duration: songDurationForSave(newDuration, $("studio-audio").duration, studio.verses, studio.song?.duration),
    verses: studio.verses,
    hidot: studio.hidot,
  };
}

interface PersistOptions {
  interactive: boolean;
  applyCut: boolean;
  validate: boolean;
}

async function persistSong(sessionId: number, options: PersistOptions): Promise<Song | null> {
  if (sessionId !== studioSessionId) return null;
  syncVersesFromLyrics(); // apply any edit still waiting for the delay

  if (!options.interactive) {
    if (!isSongSaveable()) {
      setSongSaveStatus(studio.convertingVideoSong ? "converting" : "new");
      return null;
    }
  } else if (options.validate) {
    const typedTitle = $("song-title").value.trim();
    if (!songIsReadyToSave(typedTitle)) return null;
  }

  const title =
    options.interactive && options.validate
      ? $("song-title").value.trim()
      : fallbackTitle($("song-title").value, studio.song?.title, [studio.karaokeFile?.name, studio.singerFile?.name]);
  const artist = $("song-artist").value.trim();

  // Manual cut is only applied when asked for explicitly (never mid-autosave while adjusting edges)
  const cut = options.applyCut ? cutToSave() : null;
  const cutTarget: "karaoke" | "singer" = studioPlaysSinger() ? "singer" : "karaoke";
  const { trimTo: trimSeconds, restoreFull } = recordingTrimAction({
    recordingTrimSeconds: studio.recordingTrimSeconds,
    recordingTrimApplied: studio.recordingTrimApplied,
    trimChecked: $("record-trim").checked,
    singerRecorded: studio.singerRecorded,
    recordingStale: studio.recordingStale,
    hasNewSingerFile: !!studio.singerFile,
    hasNewKaraokeFile: !!studio.karaokeFile,
    hasFullAudio: !!studio.song?.has_full_audio,
    audioTrimStart: studio.song?.audio_trim_start ?? 0,
    applyingManualCut: !!cut,
  });

  // Snapshot in-memory blobs before the async request so newer files chosen mid-save are never cleared
  const sentKaraokeFile = studio.karaokeFile;
  const sentSingerFile = studio.singerFile;
  const sentTranscript = studio.transcript;
  const sentBackground = studio.background;
  const sentBackgroundBase64 = sentBackground?.base64 ?? null;
  const sentBackgroundMime = sentBackground?.mimeType ?? "image/png";
  const removeBackground = !sentBackground && !!studio.song?.has_background;
  const sentHasPitch = hasPitchShift(studio.pitchSegments);
  cancelPendingPitchTimer();
  const sentHidaImages = new Map<string, File>();
  for (const [key, entry] of studio.pendingHidaImages.entries()) {
    sentHidaImages.set(key, entry.file);
  }

  const formData = new FormData();
  const duration = $("studio-audio").duration;
  const newDuration = cut ? (cut.to ?? duration) - cut.from : trimSeconds;
  formData.append("song_json", JSON.stringify(songToSave(title, artist, newDuration)));
  if (cut) {
    formData.append("cut_audio_from", String(cut.from));
    if (cut.to !== null) formData.append("cut_audio_to", String(cut.to));
    if (cutTarget === "singer") formData.append("cut_target", "singer");
  }
  if (trimSeconds !== null) formData.append("trim_audio_to", String(trimSeconds));
  if (restoreFull) formData.append("restore_full_audio", "1");
  if (sentKaraokeFile) {
    formData.append("audio_file", sentKaraokeFile);
  }
  // The singer version is always kept with the song, so it need not be found again when editing
  if (sentSingerFile) {
    formData.append("singer_file", sentSingerFile);
  }
  if (sentBackgroundBase64) {
    formData.append("background_png", sentBackgroundBase64);
  } else if (removeBackground) {
    formData.append("remove_background", "1");
  }
  if (sentTranscript) {
    formData.append("transcript_json", JSON.stringify(sentTranscript));
  }
  for (const [key, file] of sentHidaImages.entries()) {
    formData.append(`hida_img_${key}`, file);
  }

  setSongSaveStatus("pending");
  if (options.interactive) {
    showToast(cut && !options.validate ? "חותך את השיר ושומר..." : "שומר שיר במאגר הקבצים...", "info");
  }
  try {
    const res = await fetch("/api/songs", {
      method: "POST",
      body: formData,
    });
    if (!res.ok) throw new Error(await errorDetail(res, "שגיאה בשמירת השיר"));
    const saved: Song = await res.json();

    // Keep the in-memory library list up to date for other tabs (setlist, library)
    const at = app.songs.findIndex((s) => s.id === saved.id);
    if (at >= 0) app.songs[at] = saved;
    else app.songs.push(saved);

    if (sessionId !== studioSessionId) return saved;

    studio.song = saved;
    updateStudioDeleteUi();
    if (sentHidaImages.size > 0) {
      let updatedHidot = false;
      for (const [key, file] of sentHidaImages.entries()) {
        const cur = studio.pendingHidaImages.get(key);
        if (cur && cur.file === file) {
          URL.revokeObjectURL(cur.previewUrl);
          studio.pendingHidaImages.delete(key);
          updatedHidot = true;
        }
      }
      if (updatedHidot && Array.isArray(saved.hidot)) {
        for (const sh of saved.hidot) {
          const local = studio.hidot.find((h) => h.id === sh.id);
          if (local) {
            if (sh.question_image) local.question_image = sh.question_image;
            if (sh.answer_image) local.answer_image = sh.answer_image;
          }
        }
        renderStudioHidot();
      }
    }
    if (sentKaraokeFile && studio.karaokeFile === sentKaraokeFile && saved.has_audio) {
      studio.karaokeFile = null; // stored on the server now
    }
    if (sentSingerFile && studio.singerFile === sentSingerFile && saved.has_singer) {
      studio.singerFile = null; // stored on the server now
    }
    if (sentTranscript && studio.transcript === sentTranscript) {
      studio.transcript = null; // stored on the server now
    }
    if (trimSeconds !== null) {
      studio.recordingTrimApplied = trimSeconds;
    } else if (restoreFull) {
      studio.recordingTrimApplied = null;
    }
    if (cut) {
      // The server moved the verse times with the cut, and cut any shared-timeline singer audio the same way
      const singerWasCut = cutTarget === "singer" || studio.singerRecorded || studio.karaokeDerived;
      if (cutTarget !== "singer") studio.karaokeFile = null;
      if (singerWasCut) {
        studio.singerFile = null;
        studio.transcript = null;
        studio.transcriptFresh = false;
      }
      if (studio.singerRecorded) reloadRecordingPreviewFromServer();
      studio.recordingTrimSeconds = null;
      studio.recordingTrimApplied = null;
      studio.verses = JSON.parse(JSON.stringify(saved.verses || []));
      studio.pitchSegments = pitchSegmentsFromSong(saved);
      studio.selectedPitchIndex = 0;
      syncAppliedPitchProfile(studio.pitchSegments);
      studio.nextUntimedIndex = firstUntimedVerseIndex(studio.verses);
      studio.selectedWord = null;
      studio.expandedVerseId = null;
      studio.tapProgress = null;
      clearTimingVersions();
      clearCut();
      closeClipPopover();
      renderVersesList();
      updateLivePreview(0);
      resetStudioHistory();
    }
    if (trimSeconds !== null || restoreFull || cut || (sentKaraokeFile && sentHasPitch && saved.has_audio)) {
      // The server modified the stored audio (cut, trim, restore, or pitch-shifted a newly uploaded karaoke track)
      const track: "karaoke" | "singer" = cut && cutTarget === "singer" ? "singer" : "karaoke";
      const endpoint = track === "singer" ? "singer" : "audio";
      loadStudioAudioFromUrl(`/api/songs/${encodeURIComponent(saved.id)}/${endpoint}?v=${Date.now()}`, track);
    }
    if (studio.convertingVideoSong) {
      studio.convertingVideoSong = false; // the video was replaced by this song
      updateConvertBanner();
    }
    if (sentTranscript || sentSingerFile || cut) {
      void refreshTranscriptReview(true);
      void refreshForcedAlignmentReview(true);
    }
    updateAudioUi();
    // Only swap the background URL once a newly generated image has landed on disk (avoids flickering on other edits)
    if (sentBackground && sentBackgroundBase64 && studio.background === sentBackground && saved.has_background) {
      const savedUrl = `/api/songs/${encodeURIComponent(saved.id)}/background?v=${Date.now()}`;
      rememberSavedStudioBackground(savedUrl, sentBackgroundBase64, sentBackgroundMime);
      studio.background = {
        url: savedUrl,
        mimeType: sentBackgroundMime,
        textColor: saved.background_text_color || sentBackground.textColor || null,
      };
      updateSongThemeUi();
    }
    if (!songDirty) setSongSaveStatus("saved");
    if (options.interactive) {
      showToast(cut && !options.validate ? "השיר נחתך ונשמר בהצלחה!" : `השיר "${saved.title}" נשמר בהצלחה בספרייה!`, "success");
    }
    return saved;
  } catch (err) {
    if (sessionId === studioSessionId) {
      songDirty = true;
      noteAutosaveError();
      setSongSaveStatus("error");
    }
    showToast(err instanceof Error && err.message ? err.message : "שגיאה בשמירת השיר", "error");
    console.error(err);
    return null;
  }
}

export async function saveCurrentSong(redirect = true, options?: { applyCut?: boolean; validate?: boolean }): Promise<Song | null> {
  await flushPendingPitch();
  clearSaveTimers();
  songDirty = false;
  const sid = studioSessionId;
  const applyCut = options?.applyCut ?? true;
  const validate = options?.validate ?? true;
  const run = songSaveChain.then(() => persistSong(sid, { interactive: true, applyCut, validate }));
  songSaveChain = run;
  const saved = await run;
  if (saved && redirect && sid === studioSessionId) {
    const targetTab = studio.returnTab;
    resetStudio();
    switchTab(targetTab);
  }
  return saved;
}

function updateStudioReturnUi(): void {
  const backBtn = document.getElementById("btn-studio-back-perf");
  if (!backBtn) return;
  const label = backBtn.querySelector("span");
  if (studio.returnTab === "batch") {
    backBtn.hidden = false;
    backBtn.title = "חזרה ללוח ההכנה המרובה";
    if (label) label.textContent = "חזרה ללוח ההכנה";
  } else if (studio.returnTab === "setlist") {
    backBtn.hidden = false;
    backBtn.title = "חזרה לעריכת ההופעה";
    if (label) label.textContent = "חזרה להופעה";
  } else {
    backBtn.hidden = true;
  }
}

export function updateStudioDeleteUi(): void {
  const deleteBtn = document.getElementById("btn-delete-song");
  if (deleteBtn) deleteBtn.hidden = !studio.song;
}

export async function deleteCurrentSong(): Promise<void> {
  if (!studio.song) return;
  const title = $("song-title").value.trim() || studio.song.title || "ללא שם";
  if (!confirm(`האם אתה בטוח שברצונך למחוק את השיר "${title}"?`)) return;

  const songId = studio.song.id;
  const targetTab = studio.returnTab;
  const sid = studioSessionId;
  const deleteBtn = $("btn-delete-song");
  deleteBtn.disabled = true;
  cancelPendingSongSave();
  cancelPendingPitchTimer();
  try {
    await songSaveChain.catch(() => null);
    if (sid !== studioSessionId) return;
    const res = await fetch(`/api/songs/${encodeURIComponent(songId)}`, { method: "DELETE" });
    if (!res.ok) throw new Error(await errorDetail(res, "שגיאה במחיקת השיר"));
    app.songs = app.songs.filter((s) => s.id !== songId);
    resetStudio();
    showToast("השיר נמחק בהצלחה", "success");
    switchTab(targetTab);
  } catch (err) {
    showToast(err instanceof Error && err.message ? err.message : "שגיאה במחיקת השיר", "error");
    console.error(err);
  } finally {
    deleteBtn.disabled = false;
  }
}

export function loadSongIntoStudio(song: Song, options?: { returnTab?: TabId; silent?: boolean }): void {
  resetStudio();
  studio.returnTab = options?.returnTab ?? "library";
  updateStudioReturnUi();
  studio.song = song;
  updateStudioDeleteUi();
  studio.videoSongMode = isVideoSong(song);
  studio.pitchSegments = pitchSegmentsFromSong(song);
  studio.selectedPitchIndex = 0;
  syncAppliedPitchProfile(studio.pitchSegments);
  studio.hidot = JSON.parse(JSON.stringify(song.hidot || []));
  $("song-title").value = song.title || "";
  $("song-artist").value = song.artist || "";
  updateVideoSongStudioMode();
  renderStudioHidot();

  if (studio.videoSongMode) {
    setSongSaveStatus("saved");
    resetStudioHistory();
    syncInitialStudioDrawer();
    updateStudioRailStatus();
    switchTab("studio");
    if (!options?.silent) showToast(`נטען סרטון הקריוקי: ${song.title}`, "info", "studio-nav");
    return;
  }

  studio.youtubeUrl = song.youtube_url || null;
  studio.singerUrl = song.singer_youtube_url || null;
  studio.audioMode = song.audio_mode === "singer_only" ? "singer_only" : "two_versions";
  studio.karaokeDerived = !!song.karaoke_from_singer;
  studio.singerRecorded = !!song.singer_recorded && !!song.has_singer;
  $("karaoke-url").value = studio.youtubeUrl || "";
  $("singer-url").value = studio.singerUrl || "";
  studio.theme = songTheme(song.theme);
  studio.lyricsDisplay = songLyricsDisplay(song.lyrics_display);
  studio.brightness = validBrightness(song.stage_brightness);
  studio.textBg = validHex(song.text_bg_color);
  for (const key of COLOR_KEYS) {
    studio.colors[key] = validHex(song[key]);
  }
  studio.background = song.has_background
    ? { url: `/api/songs/${encodeURIComponent(song.id)}/background?v=${Math.floor(song.updated_at || 0)}`, textColor: song.background_text_color || null }
    : null;
  $("theme-prompt").value = song.theme_prompt || "";
  updateAiLyricsButton();

  // Join verses into raw text
  const rawText = song.verses.map((v) => v.text).join("\n\n");
  $("song-raw-lyrics").value = rawText;
  updateSongThemeUi();

  studio.verses = JSON.parse(JSON.stringify(song.verses || []));
  studio.nextUntimedIndex = studio.verses.length;
  studio.timingNeeded = !studio.verses.some(isVerseTimed); // a saved song that was timed before stays open
  $("verse-count-badge").innerText = `זוהו ${studio.verses.length} בתים`;
  resetTimelineZoom();
  renderVersesList();

  // The version keeps the browser from replaying an earlier copy of the audio after it was changed (cut or replaced)
  loadStudioAudioForSong(song);
  updateAudioUi();
  updateLivePreview(0); // the preview showed the song that was open before

  void refreshTranscriptReview(true);
  void refreshForcedAlignmentReview(true);
  void refreshStudioReviewBanner(true);
  setSongSaveStatus("saved");
  resetStudioHistory();
  if (studio.background) {
    scheduleDeferredBackgroundCache(studio.background, studioHasPlayableAudio() ? $("studio-audio") : null);
  }
  syncInitialStudioDrawer();
  updateStudioRailStatus();
  switchTab("studio");
  if (!options?.silent) showToast(`נטען השיר: ${song.title}`, "info", "studio-nav");
}

export function resetStudio(): void {
  resetStudioSessionTelemetry();
  studioSessionId++;
  cancelDeferredBackgroundCache();
  cancelPendingSongSave();
  cancelPendingVerseSync();
  cancelAutoBackground();
  resetPitchState();
  studio.song = null;
  updateStudioDeleteUi();
  studio.returnTab = "library";
  updateStudioReturnUi();
  studio.convertingVideoSong = false;
  studio.videoSongMode = false;
  studio.pitchSegments = defaultPitchSegments(0);
  studio.selectedPitchIndex = 0;
  studio.hidot = [];
  clearPendingHidaImages();
  updateVideoSongStudioMode();
  renderStudioHidot();
  updateConvertBanner();
  studio.karaokeFile = null;
  studio.singerFile = null;
  studio.youtubeUrl = null;
  studio.singerUrl = null;
  studio.audioMode = "singer_only";
  studio.karaokeDerived = false;
  studio.karaokeStale = false;
  studio.singerRecorded = false;
  studio.recordingStale = false;
  studio.recordingTrimSeconds = null;
  studio.recordingTrimApplied = null;
  clearCut();
  resetRecordingUi();
  studio.verses = [];
  studio.timingNeeded = true;
  forgetRemovedVerses();
  studio.nextUntimedIndex = 0;
  studio.expandedVerseId = null;
  studio.selectedWord = null;
  studio.tapProgress = null;
  $("song-title").value = "";
  $("song-artist").value = "";
  clearStudioArtistSuggestions();
  updateAiLyricsButton();
  $("song-raw-lyrics").value = "";
  for (const id of ["karaoke-file", "singer-file", "karaoke-url", "singer-url", "karaoke-request", "singer-request"] as const) $(id).value = "";
  document.querySelectorAll<HTMLInputElement>(".file-picker input[type=file]").forEach(syncFilePicker);
  showSourceTab("source-karaoke", "file");
  showSourceTab("source-singer", "file");
  studio.theme = "blank";
  studio.lyricsDisplay = "scroll";
  studio.colors = defaultSongColors();
  studio.textBg = DEFAULT_TEXT_BG_COLOR;
  studio.brightness = null;
  studio.background = null;
  studio.transcript = null;
  studio.transcriptFresh = false;
  studio.lastTimingAttemptId = null;
  clearTimingVersions();
  $("theme-prompt").value = "";
  updateSongThemeUi();
  $("verse-count-badge").innerText = "זוהו 0 בתים";
  resetStudioAudioPlayer();
  resetTimelineZoom();
  renderVersesList();
  updateLivePreview(0); // empty again, like the verse list
  updateAudioUi();
  void refreshTranscriptReview(true);
  void refreshForcedAlignmentReview(true);
  clearStudioReviewBanner();
  setSongSaveStatus("new");
  resetStudioHistory();
  syncInitialStudioDrawer();
  updateStudioRailStatus();
}
