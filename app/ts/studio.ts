import { $, setIcon } from "./dom.ts";
import { askVideoOptions, exportSongVideo } from "./exports.ts";
import { formatTime } from "./format.ts";
import { switchTab } from "./navigation.ts";
import { setupPlaybackSpeed } from "./playback-speed.ts";
import { app, studio } from "./state.ts";
import { setupAudioSources } from "./studio-audio.ts";
import { setupAudioCut } from "./studio-cut.ts";
import { setDrawerLayoutListener, setupStudioDrawer } from "./studio-drawer.ts";
import { flushPendingPitch, renderDawPitchLane, repositionClipPopover, setupAudioPitch } from "./studio-pitch.ts";
import { isRecording, setupSingerRecording } from "./studio-recording.ts";
import { refitStagePreview, startPreviewLoop, updateLivePreview } from "./studio-preview.ts";
import { setupStudioHidot } from "./studio-hidot.ts";
import { recordStudioChange, setupStudioHistory, syncStudioHistoryPresent } from "./studio-history.ts";
import {
  deleteCurrentSong,
  flushSongSave,
  resetStudio,
  saveCurrentSong,
  scheduleSongSave,
  setSongSaveStatus,
  setupVideoSongStudioConvert,
  updateStudioDeleteUi,
} from "./studio-song.ts";
import { renderVersesList, setupStudioTimeline, updateTimelinePlayhead } from "./studio-verses.ts";
import { drawWaveform, setupStudioWaveform } from "./studio-waveform.ts";
import { flushStudioSessionTelemetry, noteManualVerseEdit, noteManualWordEdit, noteVerseCleared } from "./telemetry.ts";
import { showToast } from "./toast.ts";
import { scheduleVerseSync } from "./verse-sync.ts";
import { handleWordKey } from "./word-editor.ts";
import { moveVerseStart, refreshWordTimes, startVerseWords, tapWord, verseHasWords, verseWords, wordCount } from "./words.ts";
import { round2 } from "./format.ts";
import { isVerseTimed } from "./verses.ts";
import type { Verse } from "./types.ts";

// The studio tab: playing the song while the verses are timed by tapping or dragging on the DAW timeline.

export function setupStudio(): void {
  const audio = $("studio-audio");
  const scrubber = $("audio-scrubber");
  const playBtn = $("btn-play-pause");
  const tapBtn = $("btn-tap-sync");
  const rawLyrics = $("song-raw-lyrics");

  // Verses are split automatically from the lyrics box as it is edited
  rawLyrics.addEventListener("input", () => {
    recordStudioChange("raw-lyrics");
    scheduleVerseSync(syncStudioHistoryPresent);
    scheduleSongSave();
  });
  for (const id of ["song-title", "song-artist", "theme-prompt"] as const) {
    $(id).addEventListener("input", () => {
      if (id === "song-title" || id === "song-artist") {
        updateLivePreview(audio.currentTime);
      }
      recordStudioChange(id);
      scheduleSongSave();
    });
  }

  setupStudioDrawer();
  setupStudioWaveform();
  setupStudioTimeline();
  setDrawerLayoutListener(() => {
    renderDawPitchLane();
    repositionClipPopover();
    refitStagePreview();
    drawWaveform(true);
  });
  setupAudioSources();
  setupSingerRecording();
  setupAudioCut();
  setupAudioPitch();
  setupStudioHidot();
  setupVideoSongStudioConvert();
  setupStudioHistory();
  setupPlaybackSpeed($("studio-speed"), () => [audio], { blurOnClick: true });
  document.querySelectorAll<HTMLInputElement>(".file-picker input[type=file]").forEach((input) => {
    input.addEventListener("change", () => syncFilePicker(input));
  });

  // Play/Pause
  playBtn.addEventListener("click", () => {
    // The button must not keep the focus: Space would activate it again (and word keys ignore focused buttons)
    playBtn.blur();
    if (audio.paused) {
      audio.play();
    } else {
      audio.pause();
    }
  });

  $("btn-stop").addEventListener("click", () => {
    $("btn-stop").blur();
    audio.pause();
    audio.currentTime = 0;
    updateLivePreview(0);
  });

  // Tap-to-Sync: Button Click
  tapBtn.addEventListener("click", () => {
    tapBtn.blur();
    recordTapTimestamp();
  });

  // Studio keyboard shortcuts: Spacebar always toggles Play/Pause; word-editor keys apply when a word is selected
  window.addEventListener("keydown", (e) => {
    if (app.activeTab !== "studio" || studio.videoSongMode || isRecording() || document.querySelector(".modal-overlay.active, #fullscreen-stage.active")) {
      return;
    }
    // Don't trigger if user is typing in an input, textarea, select, or contenteditable
    const target = e.target as HTMLElement;
    if (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.tagName === "SELECT" || target.isContentEditable) return;

    if (e.code === "Space") {
      e.preventDefault();
      if (e.repeat) return;
      if (target.tagName === "BUTTON") target.blur();
      if (audio.paused) {
        void audio.play().catch(() => {});
      } else {
        audio.pause();
      }
      return;
    }

    if (studio.timingNeeded) return;

    // With a word selected the keys edit that word
    handleWordKey(e);
  });

  // A button that still has the focus (after a click or Tab) would also be activated by the Space key's release
  window.addEventListener("keyup", (e) => {
    if (
      app.activeTab !== "studio" ||
      studio.videoSongMode ||
      isRecording() ||
      e.code !== "Space" ||
      document.querySelector(".modal-overlay.active, #fullscreen-stage.active")
    ) {
      return;
    }
    const target = e.target as HTMLElement;
    if (target.tagName === "BUTTON") e.preventDefault();
  });

  // Audio Events
  audio.addEventListener("play", () => {
    startPreviewLoop();
    setIcon($("play-icon"), "pause");
    $("play-text").innerText = "השהה";
    tapBtn.classList.add("pulsing");
  });

  audio.addEventListener("pause", () => {
    setIcon($("play-icon"), "play");
    $("play-text").innerText = "נגן";
    tapBtn.classList.remove("pulsing");
  });

  audio.addEventListener("timeupdate", () => {
    const cur = audio.currentTime;
    const dur = audio.duration || 0;
    $("audio-time-display").innerText = `${formatTime(cur)} / ${formatTime(dur)}`;
    if (dur > 0) {
      scrubber.value = String((cur / dur) * 100);
    }
    updateLivePreview(cur);
  });

  audio.addEventListener("loadedmetadata", () => {
    $("audio-time-display").innerText = `00:00.0 / ${formatTime(audio.duration)}`;
    renderVersesList();
    updateTimelinePlayhead(audio.currentTime);
    // If an immediate autosave ran right after uploading audio before metadata loaded, update the stored duration
    if (studio.song && !(studio.song.duration && studio.song.duration > 0) && Number.isFinite(audio.duration) && audio.duration > 0) {
      scheduleSongSave();
    }
  });

  scrubber.addEventListener("input", () => {
    if (audio.duration) {
      audio.currentTime = (Number(scrubber.value) / 100) * audio.duration;
      updateLivePreview(audio.currentTime);
    }
  });

  $("btn-clear-timings").addEventListener("click", () => {
    const timedCount = studio.verses.filter(isVerseTimed).length;
    studio.verses.forEach((v) => {
      v.start_time = null;
      v.end_time = null;
      delete v.lines;
    });
    studio.nextUntimedIndex = 0;
    studio.tapProgress = null;
    studio.selectedWord = null;
    studio.expandedVerseId = null;
    if (timedCount > 0) noteVerseCleared(timedCount);
    renderVersesList();
    updateLivePreview(audio.currentTime);
    recordStudioChange();
    scheduleSongSave();
    showToast("התזמונים אופסו", "info");
  });

  $("btn-studio-back-perf").addEventListener("click", () => switchTab(studio.returnTab === "batch" ? "batch" : "setlist"));
  $("btn-save-song").addEventListener("click", () => saveCurrentSong(true));
  $("btn-delete-song").addEventListener("click", () => void deleteCurrentSong());
  $("btn-studio-reset").addEventListener("click", async () => {
    await flushPendingPitch();
    await flushSongSave();
    resetStudio();
  });
  $("btn-studio-export-video").addEventListener("click", async () => {
    const options = await askVideoOptions(false, studio.song ? [studio.song] : []);
    if (!options) return;
    const saved = await saveCurrentSong(false);
    if (saved && saved.id) {
      exportSongVideo(saved.id, options);
    }
  });

  // Leaving or hiding the page must not lose a change made in the last moment
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden") {
      void flushSongSave();
      flushStudioSessionTelemetry(true);
    }
  });
  window.addEventListener("pagehide", () => {
    void flushSongSave();
    flushStudioSessionTelemetry(true);
  });
  setSongSaveStatus("new");
  updateStudioDeleteUi();
}

// The custom file pickers show the chosen file's name (or their prompt when there is none)
export function syncFilePicker(input: HTMLInputElement): void {
  const picker = input.closest(".file-picker");
  if (!picker) return;
  const label = picker.querySelector<HTMLElement>(".file-picker-name")!;
  const file = input.files && input.files[0];
  label.innerText = file ? file.name : label.dataset.placeholder!;
  picker.classList.toggle("has-file", !!file);
}

/** The verse before the one that starts at `start` ends before it (its last word + 0.8 s at most) */
function endPreviousVerse(start: number): void {
  const prev = studio.verses[studio.nextUntimedIndex - 1];
  if (!prev || prev.start_time === null) return;
  if (verseHasWords(prev)) {
    const words = verseWords(prev);
    const lastStart = words[words.length - 1]!.word.start_time;
    prev.end_time = round2(Math.max(lastStart + 0.1, Math.min(lastStart + 0.8, start - 0.1)));
    refreshWordTimes(prev);
  } else if (!prev.end_time || prev.end_time < prev.start_time) {
    prev.end_time = Math.max(prev.start_time + 1.0, start - 0.2);
    delete prev.lines;
  }
}

/**
 * A verse is done: the next tap starts the next verse that has no timing (a verse timed earlier, like one that
 * was not cleared, is never overwritten), and the verse ends before a verse that follows it closely.
 */
function finishTappedVerse(verse: Verse): void {
  const idx = studio.nextUntimedIndex;
  const next = studio.verses.findIndex((v, i) => i > idx && !isVerseTimed(v));
  studio.nextUntimedIndex = next === -1 ? studio.verses.length : next;
  const after = studio.verses.slice(idx + 1).find(isVerseTimed);
  if (after && typeof verse.end_time === "number" && verse.end_time > after.start_time! - 0.1 && verseHasWords(verse)) {
    const words = verseWords(verse);
    verse.end_time = round2(Math.max(words[words.length - 1]!.word.start_time + 0.1, after.start_time! - 0.1));
    refreshWordTimes(verse);
  }
}

function recordTapTimestamp(): void {
  const audio = $("studio-audio");
  if (audio.paused) {
    // If paused, start playback on first tap!
    audio.play();
  }

  if (studio.nextUntimedIndex >= studio.verses.length) {
    showToast("כל הבתים כבר תוזמנו! השיר מוכן.", "info");
    return;
  }

  const curTime = round2(audio.currentTime);
  const verse = studio.verses[studio.nextUntimedIndex]!;

  // Each tap sets the start of the next word of the verse; the first tap of a verse also starts the verse
  const progress = studio.tapProgress;
  if (progress && progress.verseId === verse.id && verseHasWords(verse) && progress.next < wordCount(verse)) {
    const last = tapWord(verse, progress.next, curTime);
    noteManualWordEdit();
    studio.tapProgress = last ? null : { verseId: verse.id, next: progress.next + 1 };
    if (last) finishTappedVerse(verse);
  } else if (startVerseWords(verse, curTime) && verseHasWords(verse)) {
    endPreviousVerse(curTime);
    const last = tapWord(verse, 0, curTime);
    noteManualWordEdit();
    studio.tapProgress = last ? null : { verseId: verse.id, next: 1 };
    if (last) finishTappedVerse(verse);
  } else {
    // No words to tap: the tap just starts the verse
    moveVerseStart(verse, curTime);
    noteManualVerseEdit();
    endPreviousVerse(curTime);
    studio.tapProgress = null;
    finishTappedVerse(verse);
  }
  studio.expandedVerseId = verse.id;
  renderVersesList();
  updateLivePreview(curTime);
  recordStudioChange();
  scheduleSongSave();

  // Keep the active verse block visible when zoomed in
  const activeEl = document.getElementById(`verse-row-${verse.id}`);
  if (activeEl) {
    activeEl.scrollIntoView({ behavior: "smooth", block: "nearest", inline: "nearest" });
  }
}
