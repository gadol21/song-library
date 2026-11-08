import { $, setIcon } from "./dom.ts";
import { askVideoOptions, exportSongVideo } from "./exports.ts";
import { formatTime } from "./format.ts";
import { app, studio } from "./state.ts";
import { setupAudioSources } from "./studio-audio.ts";
import { setupSingerRecording } from "./studio-recording.ts";
import { startPreviewLoop, updateLivePreview } from "./studio-preview.ts";
import { resetStudio, saveCurrentSong } from "./studio-song.ts";
import { renderVersesList } from "./studio-verses.ts";
import { showToast } from "./toast.ts";
import { scheduleVerseSync } from "./verse-sync.ts";
import { handleWordKey } from "./word-editor.ts";
import { moveVerseStart } from "./words.ts";

// The studio tab: playing the song while the verses are timed by tapping.

export function setupStudio(): void {
  const audio = $("studio-audio");
  const scrubber = $("audio-scrubber");
  const playBtn = $("btn-play-pause");
  const tapBtn = $("btn-tap-sync");
  const rawLyrics = $("song-raw-lyrics");

  // Verses are split automatically from the lyrics box as it is edited
  rawLyrics.addEventListener("input", () => {
    scheduleVerseSync();
  });

  setupAudioSources();
  setupSingerRecording();
  document.querySelectorAll<HTMLInputElement>(".file-picker input[type=file]").forEach((input) => {
    input.addEventListener("change", () => syncFilePicker(input));
  });

  // Play/Pause
  playBtn.addEventListener("click", () => {
    if (audio.paused) {
      audio.play();
    } else {
      audio.pause();
    }
  });

  $("btn-stop").addEventListener("click", () => {
    audio.pause();
    audio.currentTime = 0;
  });

  // Tap-to-Sync: Big Button Click
  tapBtn.addEventListener("click", () => recordTapTimestamp());

  // Tap-to-Sync: Spacebar listener
  window.addEventListener("keydown", (e) => {
    if (app.activeTab !== "studio") return;
    // Don't trigger if user is typing in an input or textarea
    const target = e.target as HTMLElement;
    if (target.tagName === "INPUT" || target.tagName === "TEXTAREA") return;

    // With a word selected the keys edit that word (Space plays/pauses instead of tapping a verse start)
    if (handleWordKey(e)) return;

    if (e.code === "Space") {
      e.preventDefault();
      recordTapTimestamp();
    }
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
  });

  scrubber.addEventListener("input", () => {
    if (audio.duration) {
      audio.currentTime = (Number(scrubber.value) / 100) * audio.duration;
    }
  });

  $("btn-clear-timings").addEventListener("click", () => {
    studio.verses.forEach((v) => {
      v.start_time = null;
      v.end_time = null;
      delete v.lines;
    });
    studio.nextUntimedIndex = 0;
    renderVersesList();
    updateLivePreview(audio.currentTime);
    showToast("התזמונים אופסו", "info");
  });

  $("btn-save-song").addEventListener("click", () => saveCurrentSong(true));
  $("btn-studio-reset").addEventListener("click", () => resetStudio());
  $("btn-studio-export-video").addEventListener("click", async () => {
    const options = await askVideoOptions();
    if (!options) return;
    const saved = await saveCurrentSong(false);
    if (saved && saved.id) {
      exportSongVideo(saved.id, options);
    }
  });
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

  const curTime = Number(audio.currentTime.toFixed(1));
  const verse = studio.verses[studio.nextUntimedIndex]!;
  moveVerseStart(verse, curTime);

  // Set previous verse end time
  if (studio.nextUntimedIndex > 0) {
    const prev = studio.verses[studio.nextUntimedIndex - 1]!;
    if (!prev.end_time || prev.end_time < prev.start_time!) {
      prev.end_time = Math.max(prev.start_time! + 1.0, curTime - 0.2);
      delete prev.lines;
    }
  }

  studio.nextUntimedIndex++;
  renderVersesList();
  updateLivePreview(curTime);

  // Scroll to active verse in list
  const activeEl = document.getElementById(`verse-row-${verse.id}`);
  if (activeEl) {
    activeEl.scrollIntoView({ behavior: "smooth", block: "nearest" });
  }
}
