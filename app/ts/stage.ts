import { resolveStageAppearance, setTextBackground } from "./colors.ts";
import { slideAudioUrl, slideImageUrl, slideVideoUrl } from "./custom-slides.ts";
import { $, $one, setIcon } from "./dom.ts";
import { FS_LINE_HEIGHT, fitFontPx, stageVerseLines } from "./fit-text.ts";
import { formatTime, textDirection } from "./format.ts";
import { effectiveAnswerImage, hidaImageUrl, hidaLabelAndBody, resolveHida } from "./hidot.ts";
import { html, setHtml } from "./html.ts";
import { setupPlaybackSpeed } from "./playback-speed.ts";
import type { SpeedController } from "./playback-speed.ts";
import { performanceColors } from "./performances.ts";
import { buildScrollPlan, createScrollWindowCache, fitScrollFontPx, renderScrollWindow, resetScrollWindowCache, songLyricsDisplay } from "./scroll-lyrics.ts";
import type { ScrollPlan } from "./scroll-lyrics.ts";
import { currentSetlistPlan } from "./setlist.ts";
import { isVideoSong } from "./songs.ts";
import { app, perfState } from "./state.ts";
import { renderWordFill } from "./studio-preview.ts";
import type { WordFillCache } from "./studio-preview.ts";
import { sendTelemetryEvent } from "./telemetry.ts";
import { showToast } from "./toast.ts";
import type { CustomSlide, Hida, Song } from "./types.ts";
import { playingVerseIndex } from "./verses.ts";
import { verseHasWords } from "./words.ts";

// The fullscreen live stage and music player: interleaved custom slides, hidot (question -> answer), and songs.
type StageStep =
  | { kind: "custom-slide"; slide: CustomSlide }
  | { kind: "hida-question"; song: Song; hida: Hida }
  | { kind: "hida-answer"; song: Song; hida: Hida }
  | { kind: "song"; song: Song; songNumber: number; songTotal: number };

let fsSteps: StageStep[] = [];
let fsStepIndex = 0;
let fsCurrentVerseIndex = -1;
let fsAutoSync = true;
let fsSpeed: SpeedController | null = null;
let fsAutohideTimer: ReturnType<typeof setTimeout> | undefined;
let fsSessionStartMs: number | null = null;
const fsPlayedSongIds = new Set<string>();
const fsPlayedVideoIds = new Set<string>();
let fsAutoSyncToggles = 0;

function currentStep(): StageStep | undefined {
  return fsSteps[fsStepIndex];
}

function flushStageSessionTelemetry(useBeacon: boolean): void {
  if (fsSessionStartMs === null) return;
  const durationSec = Math.max(0, Math.round(((Date.now() - fsSessionStartMs) / 1000) * 10) / 10);
  const songsPlayed = fsPlayedSongIds.size;
  const videoSongsPlayed = fsPlayedVideoIds.size;
  const autoSyncToggles = fsAutoSyncToggles;
  const setlistSize = fsSteps.filter((s) => s.kind === "song").length;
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

let fsSongSizes = { header: 22, title: 60, verse: 51, scroll: 51 };
const fsWordCache: WordFillCache = { key: null, els: [] };
const fsScrollCache = createScrollWindowCache();
let fsScrollPlan: ScrollPlan | null = null;
let fsWordFrame: number | null = null;

function computeStageSizes(song: Song): void {
  const stage = $("fullscreen-stage");
  const lyricsEl = $("fs-lyrics-text");
  const headerEl = $one("#fullscreen-stage .fs-header");
  const w = stage.clientWidth || window.innerWidth;
  const h = stage.clientHeight || window.innerHeight;
  const verses = song.verses || [];

  const progress = `בית ${verses.length} מתוך ${verses.length}`;
  const header = fitFontPx(headerEl, [[`${song.title}      ${progress}`]], w * 0.8, h * 0.07, 1.2, h * 0.07);

  const topReserved = 32 + header * 1.2 + 24;
  const bottomReserved = 170;
  const boxW = (w - 96) * 0.9;
  const boxH = h - 2 * Math.max(topReserved, bottomReserved);

  const verse = fitFontPx(lyricsEl, verses.map(stageVerseLines), boxW, boxH, FS_LINE_HEIGHT, h * 0.25);
  const titleLines = song.artist ? [song.title, "", song.artist] : [song.title];
  const title = fitFontPx(lyricsEl, [titleLines], boxW, boxH, FS_LINE_HEIGHT, h * 0.2);
  const scroll = fsScrollPlan ? fitScrollFontPx(lyricsEl, fsScrollPlan, boxW, Math.max(160, h - topReserved - 110)) : Math.max(20, verse);
  fsSongSizes = { header, title, verse: Math.max(20, verse), scroll: Math.max(20, scroll) };
  headerEl.style.fontSize = `${header}px`;
}

function exitStageScrollMode(): void {
  const stage = $("fullscreen-stage");
  const lyricsEl = $("fs-lyrics-text");
  stage.classList.remove("fs-scroll-mode");
  lyricsEl.classList.remove("scroll-lyrics-stage");
  resetScrollWindowCache(fsScrollCache);
}

function clearStageTheme(stage: HTMLElement): void {
  stage.classList.remove("theme-aurora", "theme-spotlight", "theme-ai", "fs-light-bg", "fs-showing-verse", "fs-scroll-mode");
  stage.style.backgroundImage = "";
  stage.style.background = "";
}

function applyStageColors(song: Song): void {
  const stage = $("fullscreen-stage");
  const look = resolveStageAppearance(song, performanceColors(perfState.current));
  clearStageTheme(stage);
  stage.style.setProperty("--prev-bg", look.bg);
  stage.style.setProperty("--prev-glow", look.glow);
  stage.style.setProperty("--prev-light", look.light);
  stage.style.setProperty("--prev-stage", look.stage);
  stage.style.setProperty("--stage-text-color", look.text);
  stage.style.setProperty("--stage-title-color", look.title);
  stage.style.setProperty("--prev-highlight", look.highlight);
  stage.classList.toggle("fs-light-bg", !look.lightText);
  setTextBackground(stage, look.textBg);
  if (look.theme === "aurora" || look.theme === "spotlight") {
    stage.classList.add(`theme-${look.theme}`);
  } else if (look.theme === "ai" && look.backgroundUrl) {
    stage.classList.add("theme-ai");
    stage.style.backgroundImage = `url("${look.backgroundUrl}")`;
  } else {
    stage.style.background = look.bg;
  }
}

function stepHasActiveMedia(step: StageStep | undefined): boolean {
  if (!step) return false;
  if (step.kind === "song") return true;
  if (step.kind === "custom-slide") {
    return (step.slide.kind === "video" && !!step.slide.has_video) || !!step.slide.has_audio;
  }
  return false;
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
  const cardStage = $("fs-card-stage");
  fsSpeed = setupPlaybackSpeed($("fs-speed"), () => [audio], { blurOnClick: true });

  $("fs-close-btn").addEventListener("click", () => closeFullscreenStage());
  window.addEventListener("pagehide", () => flushStageSessionTelemetry(true));

  // Clicking on a hida or silent custom slide advances directly to the next step
  cardStage.addEventListener("click", () => {
    const step = currentStep();
    if (!step) return;
    if (step.kind === "hida-question" || step.kind === "hida-answer" || step.kind === "custom-slide") {
      if (fsStepIndex + 1 < fsSteps.length) {
        loadStageStep(fsStepIndex + 1);
      }
    }
  });

  playBtn.addEventListener("click", () => {
    const step = currentStep();
    if (!stepHasActiveMedia(step)) {
      if (fsStepIndex + 1 < fsSteps.length) loadStageStep(fsStepIndex + 1);
      return;
    }
    if (audio.paused) {
      audio.play().catch((e) => console.warn(e));
    } else {
      audio.pause();
    }
  });

  const wordTick = () => {
    renderStageWords();
    fsWordFrame = audio.paused ? null : requestAnimationFrame(wordTick);
  };
  audio.addEventListener("play", () => {
    setIcon(playBtn, "pause");
    if (fsWordFrame === null) fsWordFrame = requestAnimationFrame(wordTick);
  });
  audio.addEventListener("seeked", () => {
    if (fsAutoSync && currentStep()?.kind === "song") syncStageSlideToAudio(audio.currentTime);
    renderStageWords();
  });
  audio.addEventListener("pause", () => {
    setIcon(playBtn, "play");
  });

  prevBtn.addEventListener("click", () => {
    if (fsStepIndex > 0) loadStageStep(fsStepIndex - 1);
  });

  nextBtn.addEventListener("click", () => {
    if (fsStepIndex + 1 < fsSteps.length) loadStageStep(fsStepIndex + 1);
  });

  restartBtn.addEventListener("click", () => {
    if (!stepHasActiveMedia(currentStep())) return;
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

    if (fsAutoSync && currentStep()?.kind === "song") {
      syncStageSlideToAudio(cur);
    }
  });

  audio.addEventListener("ended", () => {
    const step = currentStep();
    if (!step) return;
    if (step.kind === "custom-slide") {
      // Only fires when media_end === "advance" (loop=true repeats automatically)
      if (step.slide.media_end === "advance" && fsStepIndex + 1 < fsSteps.length) {
        loadStageStep(fsStepIndex + 1);
      }
      return;
    }
    if (step.kind === "song") {
      if (fsStepIndex + 1 < fsSteps.length) {
        const next = fsSteps[fsStepIndex + 1]!;
        if (next.kind === "song") {
          showToast("השיר הסתיים. עובר לשיר הבא בהופעה...", "info");
          setTimeout(() => {
            if (stage.classList.contains("active") && fsStepIndex + 1 < fsSteps.length) {
              loadStageStep(fsStepIndex + 1);
            }
          }, 1000);
        } else {
          // Immediately reveal the next hida or custom slide (and wait for presenter / auto-play its media)
          loadStageStep(fsStepIndex + 1);
        }
      } else {
        exitStageScrollMode();
        stage.classList.remove("fs-video", "fs-card-active", "fs-showing-verse");
        $("fs-card-stage").hidden = true;
        const lyricsEl = $("fs-lyrics-text");
        lyricsEl.classList.remove("fs-title-slide");
        fsWordCache.key = null;
        lyricsEl.innerText = "סיום ההופעה!\nתודה רבה לכולם!";
        lyricsEl.style.color = "var(--stage-title-color)";
        $("fs-next-preview").innerText = "";
      }
    }
  });

  stage.addEventListener("mousemove", () => {
    dock.classList.remove("autohide");
    clearTimeout(fsAutohideTimer);
    fsAutohideTimer = setTimeout(() => {
      dock.classList.add("autohide");
    }, 3500);
  });

  window.addEventListener("resize", () => {
    const step = currentStep();
    if (!stage.classList.contains("active") || !step || step.kind !== "song") return;
    computeStageSizes(step.song);
    const lyricsEl = $("fs-lyrics-text");
    if (stage.classList.contains("fs-scroll-mode")) {
      lyricsEl.style.fontSize = `${fsSongSizes.scroll}px`;
    } else {
      lyricsEl.style.fontSize = `${fsCurrentVerseIndex === -1 ? fsSongSizes.title : fsSongSizes.verse}px`;
    }
  });

  window.addEventListener("keydown", (e) => {
    if (!stage.classList.contains("active")) return;
    const step = currentStep();

    if (e.key === "Escape") {
      closeFullscreenStage();
    } else if (e.code === "Space") {
      e.preventDefault();
      if (!stepHasActiveMedia(step)) {
        if (fsStepIndex + 1 < fsSteps.length) loadStageStep(fsStepIndex + 1);
      } else if (audio.paused) {
        audio.play().catch(() => {});
      } else {
        audio.pause();
      }
    } else if (e.key === "ArrowRight" || e.key === "PageDown") {
      e.preventDefault();
      if (step?.kind === "song" && !isVideoSong(step.song)) {
        advanceLiveStageVerse(1);
      } else if (fsStepIndex + 1 < fsSteps.length) {
        loadStageStep(fsStepIndex + 1);
      }
    } else if (e.key === "ArrowLeft" || e.key === "PageUp") {
      e.preventDefault();
      if (step?.kind === "song" && !isVideoSong(step.song) && fsCurrentVerseIndex > -1) {
        advanceLiveStageVerse(-1);
      } else if (fsStepIndex > 0) {
        loadStageStep(fsStepIndex - 1);
      }
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      if (fsStepIndex + 1 < fsSteps.length) loadStageStep(fsStepIndex + 1);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      if (fsStepIndex > 0) loadStageStep(fsStepIndex - 1);
    }
  });
}

function buildStageSteps(): StageStep[] {
  const { items, hidaLevel } = currentSetlistPlan();
  const songsMap = new Map(app.songs.map((s) => [s.id, s]));
  const slidesMap = new Map(app.slides.map((s) => [s.id, s]));
  const totalSongs = items.filter((it) => it.type === "song" && songsMap.has(it.song_id)).length;
  const steps: StageStep[] = [];
  let songNum = 0;

  for (const it of items) {
    if (it.type === "slide") {
      const slide = slidesMap.get(it.slide_id);
      if (slide) steps.push({ kind: "custom-slide", slide });
    } else {
      const song = songsMap.get(it.song_id);
      if (!song) continue;
      songNum++;
      const hida = resolveHida(song, hidaLevel, it.hida_mode, it.hida_id);
      if (hida) {
        steps.push({ kind: "hida-question", song, hida });
        steps.push({ kind: "hida-answer", song, hida });
      }
      steps.push({ kind: "song", song, songNumber: songNum, songTotal: totalSongs });
    }
  }
  return steps;
}

export function launchFullscreenFromSetlist(): void {
  fsSteps = buildStageSteps();
  if (fsSteps.length === 0) {
    showToast("נא להוסיף לפחות שיר או שקופית להופעה", "error");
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

  loadStageStep(0);
}

function stopStageMedia(): void {
  const audio = $("fs-audio");
  audio.pause();
  audio.loop = false;
  audio.removeAttribute("src");
  audio.load();
  $("fs-cur-time").innerText = "00:00";
  $("fs-dur-time").innerText = "00:00";
  $("fs-timeline-scrubber").value = "0";
}

function renderCardStageHida(song: Song, hida: Hida, isAnswer: boolean): void {
  const stage = $("fullscreen-stage");
  const card = $("fs-card-stage");
  fsScrollPlan = null;
  exitStageScrollMode();
  stopStageMedia();
  clearStageTheme(stage);
  stage.classList.remove("fs-video");
  stage.classList.add("fs-card-active");
  card.hidden = false;

  const rawText = isAnswer ? hida.answer : hida.question;
  const { label, body } = hidaLabelAndBody(rawText, isAnswer);
  const imgFile = isAnswer ? effectiveAnswerImage(hida) : hida.question_image || null;
  const imgUrl = imgFile ? hidaImageUrl(song.id, imgFile) : null;
  const dir = textDirection(body || label);

  $("fs-dock-title").innerText = `${isAnswer ? "תשובה" : "חידה"} · ${song.title}`;
  $("fs-dock-artist").innerText = hida.difficulty === "hard" ? "רמה: קשה" : "רמה: קל";

  setHtml(
    card,
    html`
    <div class="fs-card-surface fs-card-hida${imgUrl ? " has-image" : ""}" dir="${dir}">
      <div class="fs-card-text-col">
        <span class="fs-card-badge ${isAnswer ? "is-answer" : "is-question"}">${label}</span>
        <div class="fs-card-body">${body || "—"}</div>
      </div>
      ${imgUrl ? html`<div class="fs-card-img-col"><img class="fs-card-img" src="${imgUrl}" alt=""></div>` : ""}
      <div class="fs-card-hint">${isAnswer ? "לחץ או הקש רווח / → להתחלת השיר" : "לחץ או הקש רווח / → להצגת התשובה"}</div>
    </div>
  `,
  );
  // Adapt layout to stacked if the photo is wide landscape (matching PPTX & MP4!)
  const imgEl = card.querySelector<HTMLImageElement>(".fs-card-img");
  if (imgEl) {
    imgEl.addEventListener("load", () => {
      const surface = card.querySelector(".fs-card-surface");
      if (surface && imgEl.naturalWidth / Math.max(1, imgEl.naturalHeight) >= 1.35) {
        surface.classList.add("is-stacked");
      }
    });
  }
}

function renderCardStageCustomSlide(slide: CustomSlide): void {
  const stage = $("fullscreen-stage");
  const card = $("fs-card-stage");
  const audio = $("fs-audio");
  fsScrollPlan = null;
  exitStageScrollMode();
  clearStageTheme(stage);

  $("fs-dock-title").innerText = slide.title;
  $("fs-dock-artist").innerText =
    slide.kind === "video"
      ? slide.media_end === "loop"
        ? "סרטון · לולאה"
        : "סרטון · מעבר אוטומטי"
      : slide.has_audio
        ? slide.media_end === "loop"
          ? "שקופית עם שמע · לולאה"
          : "שקופית עם שמע · מעבר אוטומטי"
        : "שקופית מותאמת";

  if (slide.kind === "video" && slide.has_video) {
    stage.classList.remove("fs-card-active");
    stage.classList.add("fs-video");
    card.hidden = true;
    audio.loop = slide.media_end === "loop";
    audio.src = slideVideoUrl(slide);
    audio.load();
    audio.play().catch(() => {});
    return;
  }

  stage.classList.remove("fs-video");
  stage.classList.add("fs-card-active");
  card.hidden = false;

  const text = (slide.text || "").trim();
  const imgUrl = slide.has_image && slide.kind === "image" ? slideImageUrl(slide) : null;
  if (!text && imgUrl) {
    setHtml(
      card,
      html`
      <div class="fs-card-fullscreen-img">
        <img src="${imgUrl}" alt="${slide.title}">
        <div class="fs-card-hint fs-card-hint-dark">לחץ או הקש → להמשך</div>
      </div>
    `,
    );
  } else {
    const dir = textDirection(text || slide.title);
    setHtml(
      card,
      html`
      <div class="fs-card-surface fs-card-caption${imgUrl ? " is-stacked has-image" : ""}" dir="${dir}">
        <div class="fs-card-caption-text">${text || slide.title}</div>
        ${imgUrl ? html`<div class="fs-card-img-col"><img class="fs-card-img" src="${imgUrl}" alt=""></div>` : ""}
        <div class="fs-card-hint">לחץ או הקש → להמשך</div>
      </div>
    `,
    );
  }

  if (slide.has_audio) {
    audio.loop = slide.media_end === "loop";
    audio.src = slideAudioUrl(slide);
    audio.load();
    audio.play().catch(() => {});
  } else {
    stopStageMedia();
  }
}

function loadStageStep(index: number): void {
  if (index < 0 || index >= fsSteps.length) return;
  fsStepIndex = index;
  const step = fsSteps[index]!;

  if (step.kind === "hida-question") {
    renderCardStageHida(step.song, step.hida, false);
    return;
  }
  if (step.kind === "hida-answer") {
    renderCardStageHida(step.song, step.hida, true);
    return;
  }
  if (step.kind === "custom-slide") {
    renderCardStageCustomSlide(step.slide);
    return;
  }

  // Regular or imported video song
  const song = step.song;
  fsPlayedSongIds.add(song.id || String(index));
  const stage = $("fullscreen-stage");
  stage.classList.remove("fs-card-active");
  $("fs-card-stage").hidden = true;
  exitStageScrollMode();

  const audio = $("fs-audio");
  audio.loop = false;
  $("fs-dock-title").innerText = `${step.songNumber}. ${song.title}`;
  $("fs-dock-artist").innerText = song.artist || "";

  const videoSong = isVideoSong(song);
  if (videoSong) fsPlayedVideoIds.add(song.id || String(index));
  stage.classList.toggle("fs-video", videoSong);
  if (videoSong) {
    fsScrollPlan = null;
    clearStageTheme(stage);
  } else {
    fsScrollPlan = songLyricsDisplay(song.lyrics_display) === "scroll" ? buildScrollPlan(song.verses || []) : null;
    applyStageColors(song);
  }
  const v = Math.floor(song.updated_at || 0);
  audio.src = videoSong ? `/api/songs/${encodeURIComponent(song.id)}/video?v=${v}` : `/api/songs/${encodeURIComponent(song.id)}/audio?v=${v}`;
  audio.load();
  if (videoSong) {
    fsCurrentVerseIndex = -1;
  } else {
    computeStageSizes(song);
    if (fsScrollPlan && fsScrollPlan.windowAppears <= 0) {
      displayStageScroll(song, 0);
    } else {
      showStageTitleSlide(song, step.songNumber, step.songTotal);
    }
  }

  audio.play().catch((e) => {
    console.log("Audio autoplay waiting for user interaction:", e);
  });
}

function showStageTitleSlide(song: Song, songNumber: number, songTotal: number): void {
  exitStageScrollMode();
  fsCurrentVerseIndex = -1;
  fsWordCache.key = null;
  const stage = $("fullscreen-stage");
  const titleEl = $("fs-song-title");
  const indexEl = $("fs-verse-index");
  const lyricsEl = $("fs-lyrics-text");
  const nextEl = $("fs-next-preview");

  stage.classList.remove("fs-showing-verse");
  titleEl.innerText = song.title;
  indexEl.innerText = `שיר ${songNumber} מתוך ${songTotal}`;
  lyricsEl.classList.add("fs-title-slide");
  setHtml(
    lyricsEl,
    html`<div class="fs-title-bar"></div><div class="fs-title-main">${song.title}</div>${song.artist ? html`<div class="fs-title-artist">${song.artist}</div>` : ""}`,
  );
  lyricsEl.style.fontSize = `${fsSongSizes.title}px`;
  lyricsEl.style.color = "";
  lyricsEl.setAttribute("dir", textDirection(song.title));

  const firstVerse = song.verses && song.verses.length > 0 ? song.verses[0]! : null;
  if (firstVerse) {
    const firstLine = firstVerse.text.split("\n")[0];
    nextEl.innerText = `הבית הראשון: ${firstLine}`;
  } else {
    nextEl.innerText = "";
  }
}

function displayStageScroll(song: Song, curTime: number): void {
  if (!fsScrollPlan) return;
  const stage = $("fullscreen-stage");
  const titleEl = $("fs-song-title");
  const indexEl = $("fs-verse-index");
  const lyricsEl = $("fs-lyrics-text");
  const nextEl = $("fs-next-preview");

  stage.classList.add("fs-showing-verse", "fs-scroll-mode");
  lyricsEl.classList.remove("fs-title-slide");
  lyricsEl.classList.add("scroll-lyrics-stage");
  lyricsEl.style.fontSize = `${fsSongSizes.scroll}px`;
  lyricsEl.style.color = "var(--stage-text-color)";
  fsWordCache.key = null;

  const activeLine = renderScrollWindow(lyricsEl, fsScrollPlan, curTime, fsScrollCache);
  fsCurrentVerseIndex = activeLine.verseIndex;
  titleEl.innerText = song.title;
  indexEl.innerText = `בית ${activeLine.verseIndex + 1} מתוך ${activeLine.verseTotal}`;

  if (activeLine.verseIndex + 1 >= activeLine.verseTotal && fsStepIndex + 1 < fsSteps.length) {
    const nextStep = fsSteps[fsStepIndex + 1]!;
    const label = nextStep.kind === "song" ? nextStep.song.title : nextStep.kind === "custom-slide" ? nextStep.slide.title : `חידה: ${nextStep.song.title}`;
    nextEl.innerText = `(הבא): ${label}`;
  } else {
    nextEl.innerText = "";
  }
}

function syncStageSlideToAudio(curTime: number): void {
  const step = currentStep();
  if (!step || step.kind !== "song") return;
  const song = step.song;
  if (!song.verses || song.verses.length === 0) return;

  if (fsScrollPlan) {
    if (curTime < fsScrollPlan.windowAppears) {
      if (fsCurrentVerseIndex !== -1) {
        showStageTitleSlide(song, step.songNumber, step.songTotal);
      }
    } else {
      displayStageScroll(song, curTime);
    }
    return;
  }

  const verseIdx = playingVerseIndex(song.verses, curTime, (v) => v.start_time! + 6.0);

  if (verseIdx !== -1 && verseIdx !== fsCurrentVerseIndex) {
    displayStageVerse(verseIdx);
  } else if (verseIdx === -1 && curTime < (song.verses[0]?.start_time || 0)) {
    if (fsCurrentVerseIndex !== -1) {
      showStageTitleSlide(song, step.songNumber, step.songTotal);
    }
  }
}

function displayStageVerse(verseIdx: number): void {
  const step = currentStep();
  if (!step || step.kind !== "song") return;
  const song = step.song;
  if (!song.verses || !song.verses[verseIdx]) return;

  exitStageScrollMode();
  fsCurrentVerseIndex = verseIdx;
  const verse = song.verses[verseIdx]!;

  const stage = $("fullscreen-stage");
  const titleEl = $("fs-song-title");
  const indexEl = $("fs-verse-index");
  const lyricsEl = $("fs-lyrics-text");
  const nextEl = $("fs-next-preview");

  stage.classList.add("fs-showing-verse");
  titleEl.innerText = song.title;
  indexEl.innerText = `בית ${verseIdx + 1} מתוך ${song.verses.length}`;

  lyricsEl.classList.remove("fs-title-slide");
  lyricsEl.style.fontSize = `${fsSongSizes.verse}px`;
  lyricsEl.style.color = "var(--stage-text-color)";
  lyricsEl.setAttribute("dir", textDirection(verse.text));
  if (verseHasWords(verse)) {
    renderStageWords();
  } else {
    fsWordCache.key = null;
    lyricsEl.innerText = stageVerseLines(verse).join("\n");
  }

  if (verseIdx + 1 < song.verses.length) {
    const nextV = song.verses[verseIdx + 1]!;
    const firstLine = nextV.text.split("\n")[0];
    nextEl.innerText = `(הבא): ${firstLine}`;
  } else if (fsStepIndex + 1 < fsSteps.length) {
    const nextStep = fsSteps[fsStepIndex + 1]!;
    const label = nextStep.kind === "song" ? nextStep.song.title : nextStep.kind === "custom-slide" ? nextStep.slide.title : `חידה: ${nextStep.song.title}`;
    nextEl.innerText = `(הבא): ${label}`;
  } else {
    nextEl.innerText = "סוף השיר";
  }
}

function renderStageWords(): void {
  const step = currentStep();
  if (!step || step.kind !== "song") return;
  const curTime = $("fs-audio").currentTime;
  if (fsScrollPlan) {
    if (curTime >= fsScrollPlan.windowAppears) {
      displayStageScroll(step.song, curTime);
    } else if (fsCurrentVerseIndex !== -1) {
      showStageTitleSlide(step.song, step.songNumber, step.songTotal);
    }
    return;
  }
  const verse = step.song.verses?.[fsCurrentVerseIndex];
  if (!verse || !verseHasWords(verse)) return;
  renderWordFill($("fs-lyrics-text"), verse, curTime, fsWordCache);
}

function advanceLiveStageVerse(direction: number): void {
  const step = currentStep();
  if (!step || step.kind !== "song") return;
  const song = step.song;
  if (!song.verses || song.verses.length === 0) {
    if (direction > 0 && fsStepIndex + 1 < fsSteps.length) loadStageStep(fsStepIndex + 1);
    else if (direction < 0 && fsStepIndex > 0) loadStageStep(fsStepIndex - 1);
    return;
  }

  const nextIdx = fsCurrentVerseIndex + direction;
  const audio = $("fs-audio");

  if (nextIdx >= 0 && nextIdx < song.verses.length) {
    const targetTime = song.verses[nextIdx]!.start_time!;
    audio.currentTime = targetTime;
    if (fsScrollPlan) {
      displayStageScroll(song, targetTime);
    } else {
      displayStageVerse(nextIdx);
    }
  } else if (nextIdx < 0) {
    if (fsCurrentVerseIndex === -1 && fsStepIndex > 0) {
      loadStageStep(fsStepIndex - 1);
    } else {
      audio.currentTime = 0;
      showStageTitleSlide(song, step.songNumber, step.songTotal);
    }
  } else if (nextIdx >= song.verses.length && direction > 0) {
    if (fsStepIndex + 1 < fsSteps.length) {
      loadStageStep(fsStepIndex + 1);
    }
  }
}

function closeFullscreenStage(): void {
  flushStageSessionTelemetry(false);
  fsScrollPlan = null;
  exitStageScrollMode();
  const stage = $("fullscreen-stage");
  clearStageTheme(stage);
  stage.classList.remove("active", "fs-video", "fs-card-active");
  $("fs-lyrics-text").classList.remove("fs-title-slide");
  $("fs-card-stage").hidden = true;
  const audio = $("fs-audio");
  audio.pause();
  audio.loop = false;
  audio.src = "";
  fsSpeed?.setSpeed(1);
  if (document.exitFullscreen) {
    document.exitFullscreen().catch(() => {});
  }
}
