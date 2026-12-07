import { setTextBackground, songHighlightColor, validHex } from "./colors.ts";
import { $, $one, setIcon } from "./dom.ts";
import { FS_LINE_HEIGHT, fitFontPx, stageVerseLines } from "./fit-text.ts";
import { formatTime, textDirection } from "./format.ts";
import { setupPlaybackSpeed } from "./playback-speed.ts";
import type { SpeedController } from "./playback-speed.ts";
import { performanceColors } from "./performances.ts";
import { currentSetlistSongs } from "./setlist.ts";
import { isVideoSong } from "./songs.ts";
import { perfState } from "./state.ts";
import { renderWordFill } from "./studio-preview.ts";
import type { WordFillCache } from "./studio-preview.ts";
import { showToast } from "./toast.ts";
import { sendTelemetryEvent } from "./telemetry.ts";
import type { Song } from "./types.ts";
import { playingVerseIndex } from "./verses.ts";
import { verseHasWords } from "./words.ts";

// The fullscreen live stage and music player: the performance's songs one after another, a verse at a time.
let fsSongs: Song[] = [];
let fsCurrentSongIndex = 0;
let fsCurrentVerseIndex = -1;
let fsAutoSync = true;
let fsSpeed: SpeedController | null = null;
let fsAutohideTimer: ReturnType<typeof setTimeout> | undefined;
let fsSessionStartMs: number | null = null;
const fsPlayedSongIds = new Set<string>();
const fsPlayedVideoIds = new Set<string>();
let fsAutoSyncToggles = 0;

function flushStageSessionTelemetry(useBeacon: boolean): void {
  if (fsSessionStartMs === null) return;
  const durationSec = Math.max(0, Math.round(((Date.now() - fsSessionStartMs) / 1000) * 10) / 10);
  const songsPlayed = fsPlayedSongIds.size;
  const videoSongsPlayed = fsPlayedVideoIds.size;
  const autoSyncToggles = fsAutoSyncToggles;
  const setlistSize = fsSongs.length;
  fsSessionStartMs = null;
  fsPlayedSongIds.clear();
  fsPlayedVideoIds.clear();
  fsAutoSyncToggles = 0;
  sendTelemetryEvent(
    {
      event_type: "stage_session",
      song_count: setlistSize,
      changed_count: songsPlayed,
      duration_sec: durationSec,
      detail: {
        video_songs_played: videoSongsPlayed,
        auto_sync_toggles: autoSyncToggles,
      },
    },
    useBeacon,
  );
}
// Font sizes (px) for the current song on the live stage, fitted to its longest title/verse
let fsSongSizes = { header: 22, title: 60, verse: 51 };
// The word elements of the verse on the stage, whose fill follows the audio, and the animation frame that redraws them
const fsWordCache: WordFillCache = { key: null, els: [] };
let fsWordFrame: number | null = null;

function computeStageSizes(song: Song): void {
  const stage = $("fullscreen-stage");
  const lyricsEl = $("fs-lyrics-text");
  const headerEl = $one("#fullscreen-stage .fs-header");
  const w = stage.clientWidth || window.innerWidth;
  const h = stage.clientHeight || window.innerHeight;
  const verses = song.verses || [];

  // Header: song title + progress label on one line, up to 7% of the screen height
  const progress = `בית ${verses.length} מתוך ${verses.length}`;
  const header = fitFontPx(headerEl, [[`${song.title}      ${progress}`]], w * 0.8, h * 0.07, 1.2, h * 0.07);

  // Lyrics are centered, so keep them clear of the header on top and the footer + player dock below
  const topReserved = 32 + header * 1.2 + 24;
  const bottomReserved = 170;
  const boxW = (w - 96) * 0.9;
  const boxH = h - 2 * Math.max(topReserved, bottomReserved);

  const verse = fitFontPx(lyricsEl, verses.map(stageVerseLines), boxW, boxH, FS_LINE_HEIGHT, h * 0.25);
  const titleLines = song.artist ? [song.title, "", song.artist] : [song.title];
  const title = fitFontPx(lyricsEl, [titleLines], boxW, boxH, FS_LINE_HEIGHT, h * 0.2);
  fsSongSizes = { header, title, verse: Math.max(20, verse) };
  headerEl.style.fontSize = `${header}px`;
}

// A song's colors on the live stage: its own, else the (older) performance's, else the defaults
function applyStageColors(song: Song): void {
  const stage = $("fullscreen-stage");
  const fallback = performanceColors(perfState.current);
  const pick = (key: "bg_color" | "text_color" | "title_color") => (song && validHex(song[key])) || fallback[key];
  stage.style.background = pick("bg_color");
  stage.style.setProperty("--stage-text-color", pick("text_color"));
  stage.style.setProperty("--stage-title-color", pick("title_color"));
  stage.style.setProperty("--prev-highlight", songHighlightColor(song, pick("text_color")));
  setTextBackground(stage, song.text_bg_color);
}

export function setupFullscreenStage(): void {
  const stage = $("fullscreen-stage");
  const audio = $("fs-audio");
  const playBtn = $("fs-play-btn");
  const prevBtn = $("fs-prev-song");
  const nextBtn = $("fs-next-song");
  const restartBtn = $("fs-restart-song");
  const scrubber = $("fs-timeline-scrubber");
  const autoSyncBtn = $("fs-toggle-autosync");
  const dock = $("fs-player-dock");
  fsSpeed = setupPlaybackSpeed($("fs-speed"), () => [audio], { blurOnClick: true });

  $("fs-close-btn").addEventListener("click", () => closeFullscreenStage());
  window.addEventListener("pagehide", () => flushStageSessionTelemetry(true));

  // Audio Playback Events
  playBtn.addEventListener("click", () => {
    if (audio.paused) {
      audio.play().catch((e) => console.warn(e));
    } else {
      audio.pause();
    }
  });

  // timeupdate fires only ~4 times a second, so a word's fill is driven by animation frames while playing
  const wordTick = () => {
    renderStageWords();
    fsWordFrame = audio.paused ? null : requestAnimationFrame(wordTick);
  };
  audio.addEventListener("play", () => {
    setIcon(playBtn, "pause");
    if (fsWordFrame === null) fsWordFrame = requestAnimationFrame(wordTick);
  });
  audio.addEventListener("seeked", renderStageWords);

  audio.addEventListener("pause", () => {
    setIcon(playBtn, "play");
  });

  prevBtn.addEventListener("click", () => {
    if (fsCurrentSongIndex > 0) {
      loadLiveStageSong(fsCurrentSongIndex - 1);
    }
  });

  nextBtn.addEventListener("click", () => {
    if (fsCurrentSongIndex + 1 < fsSongs.length) {
      loadLiveStageSong(fsCurrentSongIndex + 1);
    }
  });

  restartBtn.addEventListener("click", () => {
    audio.currentTime = 0;
    audio.play().catch(() => {});
  });

  autoSyncBtn.addEventListener("click", () => {
    fsAutoSync = !fsAutoSync;
    fsAutoSyncToggles++;
    $("fs-autosync-dot").classList.toggle("on", fsAutoSync);
    $("fs-autosync-label").innerText = fsAutoSync ? "סנכרון מוזיקה: פועל" : "סנכרון מוזיקה: כבוי";
    showToast(fsAutoSync ? "סנכרון שקופיות אוטומטי הופעל" : "סנכרון מוזיקה כבוי (מעבר ידני)", "info");
  });

  scrubber.addEventListener("input", () => {
    if (audio.duration) {
      audio.currentTime = (Number(scrubber.value) / 100) * audio.duration;
    }
  });

  audio.addEventListener("timeupdate", () => {
    const cur = audio.currentTime;
    const dur = audio.duration || 0;
    $("fs-cur-time").innerText = formatTime(cur).split(".")[0]!;
    $("fs-dur-time").innerText = formatTime(dur).split(".")[0]!;
    if (dur > 0) {
      scrubber.value = String((cur / dur) * 100);
    }

    if (fsAutoSync) {
      syncStageSlideToAudio(cur);
    }
  });

  audio.addEventListener("ended", () => {
    if (fsCurrentSongIndex + 1 < fsSongs.length) {
      showToast("השיר הסתיים. עובר לשיר הבא בהופעה...", "info");
      setTimeout(() => {
        loadLiveStageSong(fsCurrentSongIndex + 1);
      }, 1000);
    } else {
      stage.classList.remove("fs-video");
      $("fs-lyrics-text").innerText = "סיום ההופעה!\nתודה רבה לכולם!";
      $("fs-lyrics-text").style.color = "var(--stage-title-color)";
      $("fs-next-preview").innerText = "";
    }
  });

  // Autohide dock on mouse inactivity
  stage.addEventListener("mousemove", () => {
    dock.classList.remove("autohide");
    clearTimeout(fsAutohideTimer);
    fsAutohideTimer = setTimeout(() => {
      dock.classList.add("autohide");
    }, 3500);
  });

  window.addEventListener("resize", () => {
    const song = fsSongs[fsCurrentSongIndex];
    if (!stage.classList.contains("active") || !song) return;
    computeStageSizes(song);
    const lyricsEl = $("fs-lyrics-text");
    lyricsEl.style.fontSize = `${fsCurrentVerseIndex === -1 ? fsSongSizes.title : fsSongSizes.verse}px`;
  });

  // Keyboard navigation
  window.addEventListener("keydown", (e) => {
    if (!stage.classList.contains("active")) return;

    if (e.key === "Escape") {
      closeFullscreenStage();
    } else if (e.code === "Space") {
      e.preventDefault();
      if (audio.paused) {
        audio.play().catch(() => {});
      } else {
        audio.pause();
      }
    } else if (e.key === "ArrowRight" || e.key === "PageDown") {
      e.preventDefault();
      advanceLiveStageVerse(1);
    } else if (e.key === "ArrowLeft" || e.key === "PageUp") {
      e.preventDefault();
      advanceLiveStageVerse(-1);
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      if (fsCurrentSongIndex + 1 < fsSongs.length) loadLiveStageSong(fsCurrentSongIndex + 1);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      if (fsCurrentSongIndex > 0) loadLiveStageSong(fsCurrentSongIndex - 1);
    }
  });
}

export function launchFullscreenFromSetlist(): void {
  fsSongs = currentSetlistSongs();
  if (fsSongs.length === 0) {
    showToast("נא להוסיף לפחות שיר אחד להופעה", "error");
    return;
  }

  fsSessionStartMs = Date.now();
  fsPlayedSongIds.clear();
  fsPlayedVideoIds.clear();
  fsAutoSyncToggles = 0;

  const stage = $("fullscreen-stage");
  stage.classList.add("active");
  if (document.documentElement.requestFullscreen) {
    document.documentElement.requestFullscreen().catch(() => {});
  }

  loadLiveStageSong(0);
}

function loadLiveStageSong(index: number): void {
  if (index < 0 || index >= fsSongs.length) return;
  fsCurrentSongIndex = index;
  const song = fsSongs[index]!;
  fsPlayedSongIds.add(song.id || String(index));
  applyStageColors(song);

  const audio = $("fs-audio");
  $("fs-dock-title").innerText = `${index + 1}. ${song.title}`;
  $("fs-dock-artist").innerText = song.artist || "";

  // An imported karaoke video fills the stage as it is; our songs show their title slide and then the lyrics
  const videoSong = isVideoSong(song);
  if (videoSong) fsPlayedVideoIds.add(song.id || String(index));
  $("fullscreen-stage").classList.toggle("fs-video", videoSong);
  audio.src = videoSong ? `/api/songs/${encodeURIComponent(song.id)}/video` : `/api/songs/${song.id}/audio`;
  audio.load();
  if (videoSong) {
    fsCurrentVerseIndex = -1;
  } else {
    computeStageSizes(song);
    showStageTitleSlide(song);
  }

  // Auto-play audio
  audio.play().catch((e) => {
    console.log("Audio autoplay waiting for user interaction:", e);
  });
}

function showStageTitleSlide(song: Song): void {
  fsCurrentVerseIndex = -1;
  const titleEl = $("fs-song-title");
  const indexEl = $("fs-verse-index");
  const lyricsEl = $("fs-lyrics-text");
  const nextEl = $("fs-next-preview");

  titleEl.innerText = song.title;
  indexEl.innerText = `שיר ${fsCurrentSongIndex + 1} מתוך ${fsSongs.length}`;
  lyricsEl.innerText = song.title + (song.artist ? `\n\n${song.artist}` : "");
  lyricsEl.style.fontSize = `${fsSongSizes.title}px`;
  lyricsEl.style.color = "var(--stage-title-color)";
  lyricsEl.setAttribute("dir", textDirection(song.title));

  const firstVerse = song.verses && song.verses.length > 0 ? song.verses[0]! : null;
  if (firstVerse) {
    const firstLine = firstVerse.text.split("\n")[0];
    nextEl.innerText = `הבית הראשון: ${firstLine}`;
  } else {
    nextEl.innerText = "";
  }
}

function syncStageSlideToAudio(curTime: number): void {
  const song = fsSongs[fsCurrentSongIndex];
  if (!song || !song.verses || song.verses.length === 0) return;

  // Find matching verse
  const verseIdx = playingVerseIndex(song.verses, curTime, (v) => v.start_time! + 6.0);

  if (verseIdx !== -1 && verseIdx !== fsCurrentVerseIndex) {
    displayStageVerse(verseIdx);
  } else if (verseIdx === -1 && curTime < (song.verses[0]?.start_time || 0)) {
    if (fsCurrentVerseIndex !== -1) {
      showStageTitleSlide(song);
    }
  }
}

function displayStageVerse(verseIdx: number): void {
  const song = fsSongs[fsCurrentSongIndex];
  if (!song || !song.verses || !song.verses[verseIdx]) return;

  fsCurrentVerseIndex = verseIdx;
  const verse = song.verses[verseIdx]!;

  const titleEl = $("fs-song-title");
  const indexEl = $("fs-verse-index");
  const lyricsEl = $("fs-lyrics-text");
  const nextEl = $("fs-next-preview");

  titleEl.innerText = song.title;
  indexEl.innerText = `בית ${verseIdx + 1} מתוך ${song.verses.length}`;

  lyricsEl.style.fontSize = `${fsSongSizes.verse}px`;
  lyricsEl.style.color = "var(--stage-text-color)";
  lyricsEl.setAttribute("dir", textDirection(verse.text));
  if (verseHasWords(verse)) {
    renderStageWords();
  } else {
    lyricsEl.innerText = stageVerseLines(verse).join("\n");
  }

  if (verseIdx + 1 < song.verses.length) {
    const nextV = song.verses[verseIdx + 1]!;
    const firstLine = nextV.text.split("\n")[0];
    nextEl.innerText = `(הבא): ${firstLine}`;
  } else {
    if (fsCurrentSongIndex + 1 < fsSongs.length) {
      nextEl.innerText = `(השיר הבא): ${fsSongs[fsCurrentSongIndex + 1]!.title}`;
    } else {
      nextEl.innerText = "סוף השיר";
    }
  }
}

// A verse with word timing: the words fill in as they are sung, like the exported video
function renderStageWords(): void {
  const verse = fsSongs[fsCurrentSongIndex]?.verses?.[fsCurrentVerseIndex];
  if (!verse || !verseHasWords(verse)) return;
  renderWordFill($("fs-lyrics-text"), verse, $("fs-audio").currentTime, fsWordCache);
}

function advanceLiveStageVerse(direction: number): void {
  const song = fsSongs[fsCurrentSongIndex];
  if (!song || !song.verses || song.verses.length === 0) return;

  const nextIdx = fsCurrentVerseIndex + direction;
  const audio = $("fs-audio");

  if (nextIdx >= 0 && nextIdx < song.verses.length) {
    // Jump audio to verse start time and display verse
    audio.currentTime = song.verses[nextIdx]!.start_time!;
    displayStageVerse(nextIdx);
  } else if (nextIdx < 0) {
    audio.currentTime = 0;
    showStageTitleSlide(song);
  } else if (nextIdx >= song.verses.length && direction > 0) {
    if (fsCurrentSongIndex + 1 < fsSongs.length) {
      loadLiveStageSong(fsCurrentSongIndex + 1);
    }
  }
}

function closeFullscreenStage(): void {
  flushStageSessionTelemetry(false);
  const stage = $("fullscreen-stage");
  stage.classList.remove("active", "fs-video");
  const audio = $("fs-audio");
  audio.pause();
  audio.src = "";
  fsSpeed?.setSpeed(1);
  if (document.exitFullscreen) {
    document.exitFullscreen().catch(() => {});
  }
}
